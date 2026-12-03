//! Output for people (`human`) and for agents and CI (`json`). See SPEC §8.
//!
//! JSON schema (stable; `schemaVersion` changes on breaking edits):
//! `{ schemaVersion, status: "pass"|"bug"|"error", file, testCase, schedules, durationMs,
//!    bug?: { kind, message, machine, state, location, trace: [step],
//!            confirmation?: { confirmed, note } }, diagnostics: [diag] }`
//! (`confirmation` only with `--confirm`.)

use serde_json::{json, Value};

use crate::check::{CheckReport, Status, TraceStep};
use crate::diag::{Diagnostic, LineIndex, Location};

/// Human output shows this many steps of a long trace's start and end.
const TRACE_HEAD: usize = 40;
const TRACE_TAIL: usize = 60;

pub const SCHEMA_VERSION: u32 = 1;

/// Exit codes: 0 = pass, 1 = bug found, 2 = model or compile error, 3 = internal error.
pub fn exit_code(r: &CheckReport) -> i32 {
    match r.status {
        Status::Pass => 0,
        Status::Bug(_) => 1,
        Status::Error => 2,
    }
}

fn loc_json(l: &Option<Location>) -> Value {
    l.as_ref().map(|l| l.to_json()).unwrap_or(Value::Null)
}

fn step_json(i: usize, s: &TraceStep) -> Value {
    json!({
        "step": i + 1,
        "kind": s.kind,
        "machine": s.machine,
        "state": s.state,
        "event": s.event,
        "target": s.target,
        "payload": s.payload,
        "text": s.text,
        "location": loc_json(&s.location),
    })
}

pub fn json(file: &str, index: &LineIndex, r: &CheckReport) -> Value {
    let status = match r.status {
        Status::Pass => "pass",
        Status::Bug(_) => "bug",
        Status::Error => "error",
    };
    let bug = match &r.status {
        Status::Bug(b) => json!({
            "kind": b.kind,
            "message": b.message,
            "machine": b.machine,
            "state": b.state,
            "location": loc_json(&b.location),
            "trace": b.trace.iter().enumerate().map(|(i, s)| step_json(i, s)).collect::<Vec<_>>(),
        }),
        _ => Value::Null,
    };
    let mut v = json!({
        "schemaVersion": SCHEMA_VERSION,
        "status": status,
        "file": file,
        "testCase": r.test_case,
        "schedules": r.schedules,
        "durationMs": r.duration_ms as u64,
        "diagnostics": r.diagnostics.iter().map(|d| d.to_json(file, index)).collect::<Vec<_>>(),
    });
    if !bug.is_null() {
        v["bug"] = bug;
    }
    if let Status::Bug(b) = &r.status {
        if let Some(c) = &b.confirmation {
            v["bug"]["confirmation"] = json!({ "confirmed": c.confirmed, "note": c.note });
        }
    }
    v
}

pub fn diagnostics_json(file: &str, index: &LineIndex, diags: &[Diagnostic]) -> Value {
    json!({
        "schemaVersion": SCHEMA_VERSION,
        "status": "error",
        "file": file,
        "testCase": Value::Null,
        "schedules": 0,
        "durationMs": 0,
        "diagnostics": diags.iter().map(|d| d.to_json(file, index)).collect::<Vec<_>>(),
    })
}

fn payload_text(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let parts: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{k}: {}", payload_text(v)))
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
        Value::Array(xs) => {
            let parts: Vec<String> = xs.iter().map(payload_text).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn human(file: &str, index: &LineIndex, r: &CheckReport, color: bool) -> String {
    let (red, green, bold, dim, reset) = if color {
        ("\x1b[31m", "\x1b[32m", "\x1b[1m", "\x1b[2m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    let mut out = String::new();
    let tc = r.test_case.as_deref().unwrap_or("?");
    match &r.status {
        Status::Pass => out.push_str(&format!(
            "{green}{bold}pass{reset} {tc}: no bugs in {} schedules ({} ms)\n",
            r.schedules, r.duration_ms
        )),
        Status::Error => {
            for d in &r.diagnostics {
                out.push_str(&d.render(file, index, color));
            }
        }
        Status::Bug(b) => {
            out.push_str(&format!(
                "{red}{bold}bug{reset}{bold} in {tc} ({}): {}{reset}\n",
                b.kind, b.message
            ));
            if let Some(l) = &b.location {
                let where_ = match (&b.machine, &b.state) {
                    (Some(m), Some(s)) => format!(" ({m} in state {s})"),
                    _ => String::new(),
                };
                out.push_str(&format!("  at {l}{where_}\n"));
                out.push_str(&format!(
                    "  {dim}{} |{reset} {}\n",
                    l.line,
                    index.line_text(l.line).trim()
                ));
            }
            out.push_str(&format!(
                "{dim}found after {} schedules ({} ms){reset}\n",
                r.schedules, r.duration_ms
            ));
            if let Some(c) = &b.confirmation {
                if c.confirmed {
                    out.push_str(&format!(
                        "{green}confirmed by Snap Pea:{reset} {}\n",
                        c.note
                    ));
                } else {
                    out.push_str(&format!(
                        "{red}{bold}not confirmed by Snap Pea:{reset} {}\n",
                        c.note
                    ));
                }
            }
            out.push_str("\ntrace:\n");
            let width = b.trace.len().to_string().len();
            // A liveness bug's trace can run to the step bound: show its start and its end.
            let (head, tail) = (TRACE_HEAD, TRACE_TAIL);
            let long = b.trace.len() > head + tail + 1;
            for (i, s) in b.trace.iter().enumerate() {
                if long && i >= head && i < b.trace.len() - tail {
                    if i == head {
                        out.push_str(&format!(
                            "  {dim}{:>width$}  ... {} steps omitted (--json has the full trace){reset}\n",
                            "",
                            b.trace.len() - head - tail
                        ));
                    }
                    continue;
                }
                let what = match s.kind.as_str() {
                    "send" => format!(
                        "{} sends {}{} to {}",
                        s.machine.as_deref().unwrap_or("?"),
                        s.event.as_deref().unwrap_or("?"),
                        s.payload
                            .as_ref()
                            .map(|p| format!(" {}", payload_text(p)))
                            .unwrap_or_default(),
                        s.target.as_deref().unwrap_or("?")
                    ),
                    "announce" => format!(
                        "{} announces {}{}",
                        s.machine.as_deref().unwrap_or("?"),
                        s.event.as_deref().unwrap_or("?"),
                        s.payload
                            .as_ref()
                            .map(|p| format!(" {}", payload_text(p)))
                            .unwrap_or_default()
                    ),
                    "dequeue" => format!(
                        "{} handles {} in {}",
                        s.machine.as_deref().unwrap_or("?"),
                        s.event.as_deref().unwrap_or("?"),
                        s.state.as_deref().unwrap_or("?")
                    ),
                    "enter" => format!(
                        "{} enters {}",
                        s.machine.as_deref().unwrap_or("?"),
                        s.state.as_deref().unwrap_or("?")
                    ),
                    "monitor" => format!(
                        "{} observes {}{} in {}",
                        s.machine.as_deref().unwrap_or("?"),
                        s.event.as_deref().unwrap_or("?"),
                        s.payload
                            .as_ref()
                            .map(|p| format!(" {}", payload_text(p)))
                            .unwrap_or_default(),
                        s.state.as_deref().unwrap_or("?")
                    ),
                    "bug" => format!("{red}{}{reset}", s.text),
                    _ => s.text.clone(),
                };
                let at = s
                    .location
                    .as_ref()
                    .map(|l| format!("  {dim}{}:{}{reset}", l.line, l.col))
                    .unwrap_or_default();
                out.push_str(&format!("  {dim}{:>width$}.{reset} {what}{at}\n", i + 1));
            }
        }
    }
    out
}
