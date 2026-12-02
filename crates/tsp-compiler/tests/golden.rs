//! Golden tests. Run with `UPDATE=1 cargo test` to rewrite the expected files.
//!
//! - `tests/lower/*.ts` → `*.p`: the generated P.
//! - `tests/invalid/*.ts` → `*.stderr`: the rendered diagnostics (every case must fail).

use std::path::{Path, PathBuf};

use tsp_compiler::lower::lower;

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(name)
}

fn cases(name: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir(name))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "ts"))
        .collect();
    v.sort();
    v
}

/// Compares `actual` with the file at `expected`, or writes it with UPDATE=1.
fn golden(expected: &Path, actual: &str) -> Result<(), String> {
    if std::env::var_os("UPDATE").is_some() {
        std::fs::write(expected, actual).unwrap();
        return Ok(());
    }
    let want = std::fs::read_to_string(expected)
        .map_err(|_| format!("missing {} (run with UPDATE=1)", expected.display()))?;
    if want == actual {
        Ok(())
    } else {
        Err(format!(
            "{} differs:\n--- expected\n{want}\n--- actual\n{actual}",
            expected.display()
        ))
    }
}

/// The file name relative to `tests/`, so goldens don't depend on the checkout path.
fn rel(p: &Path) -> String {
    let parent = p.parent().unwrap().file_name().unwrap().to_str().unwrap();
    format!("{parent}/{}", p.file_name().unwrap().to_str().unwrap())
}

#[test]
fn lower_goldens() {
    let mut failures = Vec::new();
    for case in cases("lower") {
        let src = std::fs::read_to_string(&case).unwrap();
        let out = lower(&rel(&case), &src);
        let Some(l) = out.lowered else {
            let msgs: Vec<String> = out
                .diagnostics
                .iter()
                .map(|d| d.render(&rel(&case), &out.index, false))
                .collect();
            failures.push(format!(
                "{} failed to lower:\n{}",
                case.display(),
                msgs.join("")
            ));
            continue;
        };
        // The generated P must also compile in snappea.
        if let Err(d) = tsp_compiler::check::compile_p(&l) {
            failures.push(format!(
                "{}: generated P is rejected: {:?}",
                case.display(),
                d
            ));
        }
        if let Err(e) = golden(&case.with_extension("p"), &l.p_source) {
            failures.push(e);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn invalid_models_are_rejected_with_located_errors() {
    let mut failures = Vec::new();
    for case in cases("invalid") {
        let src = std::fs::read_to_string(&case).unwrap();
        let name = rel(&case);
        let out = lower(&name, &src);
        if out.lowered.is_some() || out.diagnostics.is_empty() {
            failures.push(format!("{name} was accepted"));
            continue;
        }
        for d in &out.diagnostics {
            if d.span.is_none() {
                failures.push(format!(
                    "{name}: diagnostic without a location: {}",
                    d.message
                ));
            }
        }
        let rendered: String = out
            .diagnostics
            .iter()
            .map(|d| d.render(&name, &out.index, false))
            .collect();
        if let Err(e) = golden(&case.with_extension("stderr"), &rendered) {
            failures.push(e);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
