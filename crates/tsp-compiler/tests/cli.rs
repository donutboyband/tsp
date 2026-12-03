//! The CLI contract (docs/CLI.md): exit codes and JSON shapes, run against the real binary.

use std::path::{Path, PathBuf};
use std::process::Command;

fn tsp(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tsp"))
        .args(args)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// A scratch copy of the KYC model, with `edit` applied, in its own temp dir.
fn kyc_variant(name: &str, edit: impl Fn(&str) -> String) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tsp-cli-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = std::fs::read_to_string(tests_dir().join("lower/kyc.ts")).unwrap();
    let path = dir.join("kyc.ts");
    std::fs::write(&path, edit(&src)).unwrap();
    path
}

#[test]
fn exit_codes() {
    let pass = kyc_variant("pass", |s| s.to_string());
    let bug = kyc_variant("bug", |s| {
        s.replace(
            r#"ignore: ["VerifyResult", "Timeout"],"#,
            r#"ignore: ["Timeout"],"#,
        )
    });
    let invalid = tests_dir().join("invalid/async.ts");
    assert_eq!(tsp(&["check", pass.to_str().unwrap()]).0, 0);
    assert_eq!(tsp(&["check", bug.to_str().unwrap()]).0, 1);
    assert_eq!(tsp(&["check", invalid.to_str().unwrap()]).0, 2);
    assert_eq!(tsp(&["check", "/no/such/file.ts"]).0, 2);
    assert_eq!(
        tsp(&["check", pass.to_str().unwrap(), "--test", "nope"]).0,
        2
    );
    assert_eq!(
        tsp(&["check", pass.to_str().unwrap(), "--schedules", "many"]).0,
        2
    );
    assert_eq!(tsp(&["frobnicate", pass.to_str().unwrap()]).0, 2);
    let pct = |depth: &str| {
        tsp(&[
            "check",
            bug.to_str().unwrap(),
            "--strategy",
            "pct",
            "--pct-depth",
            depth,
        ])
        .0
    };
    assert_eq!(pct("3"), 1);
    assert_eq!(pct("0"), 2);
}

#[test]
fn json_is_one_object_per_test_and_parses() {
    let bug = kyc_variant("json", |s| {
        s.replace(
            r#"ignore: ["VerifyResult", "Timeout"],"#,
            r#"ignore: ["Timeout"],"#,
        )
    });
    let (code, out, _) = tsp(&["check", bug.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1);
    let v: serde_json::Value = serde_json::from_str(&out).expect("valid JSON on stdout");
    assert_eq!(v["status"], "bug");
    for key in [
        "schemaVersion",
        "file",
        "testCase",
        "schedules",
        "durationMs",
        "diagnostics",
    ] {
        assert!(v.get(key).is_some(), "missing {key}");
    }
    // Errors are JSON too, on stdout, with located diagnostics.
    let (code, out, _) = tsp(&[
        "check",
        tests_dir().join("invalid/random.ts").to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 2);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], "error");
    assert_eq!(v["diagnostics"][0]["code"], "tsp/no-random");
    assert!(v["diagnostics"][0]["location"]["line"].is_number());
}

#[test]
fn a_file_with_several_tests_checks_each() {
    let two = kyc_variant("two", |s| {
        format!("{s}\nexport const tcSecond = test({{ main: Driver, machines: [Driver, Application, FlakyVendor, Timer] }});\n")
    });
    let (code, out, _) = tsp(&["check", two.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let names: Vec<&str> = v
        .as_array()
        .expect("array for several tests")
        .iter()
        .map(|r| r["testCase"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["tcMain", "tcSecond"]);
    let (_, out, _) = tsp(&[
        "check",
        two.to_str().unwrap(),
        "--test",
        "tcSecond",
        "--json",
    ]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap()["testCase"],
        "tcSecond"
    );
    let (_, out, _) = tsp(&["list-tests", two.to_str().unwrap()]);
    assert_eq!(out.lines().collect::<Vec<_>>(), ["tcMain", "tcSecond"]);
}

#[test]
fn directory_mode_and_emit_p() {
    let dir = tests_dir().join("semantics");
    let emit = std::env::temp_dir().join(format!("tsp-cli-{}-emit", std::process::id()));
    let (code, out, _) = tsp(&[
        "check",
        dir.to_str().unwrap(),
        "--json",
        "--emit-p",
        emit.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        std::fs::read_dir(&dir).unwrap().count()
    );
    assert!(emit.join("values.p").exists() && emit.join("control.p").exists());
}
