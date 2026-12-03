//! The `tsp` CLI (SPEC §9).
//!
//!   tsp check <file.ts|dir> [--test <name>] [--schedules N] [--max-steps N] [--seed N]
//!                       [--workers N] [--strategy auto|random|pct|pos] [--engine snappea|native]
//!                       [--confirm] [--json] [--emit-p <dir>]
//!   tsp lower <file.ts> [-o out.p]
//!   tsp list-tests <file.ts> [--json]
//!
//! `--workers` defaults to 1 for Snap Pea and to every core for `--engine native`.

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::io::IsTerminal;
use std::process::ExitCode;

use tsp_compiler::check::{self, CheckOptions};
use tsp_compiler::lower;
use tsp_compiler::report;

const USAGE: &str = "usage:
  tsp check <file.ts|dir> [--test <name>] [--schedules N] [--max-steps N] [--seed N] [--workers N]
            [--strategy auto|random|pct|pos] [--engine snappea|native] [--confirm] [--json]
            [--emit-p <dir>]
  tsp lower <file.ts> [-o out.p]
  tsp list-tests <file.ts> [--json]

--workers N runs N checker threads; 0 means every core. The default is 1 for Snap Pea and
every core for --engine native (whose results don't depend on the worker count).
--confirm (with --engine native) replays a bug's schedule on Snap Pea and reports whether
it fails the same way there.

exit codes: 0 pass, 1 bug found, 2 model or compile error, 3 internal error";

struct Args {
    cmd: String,
    file: String,
    json: bool,
    out: Option<String>,
    emit_p: Option<String>,
    opts: CheckOptions,
}

fn parse() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or(USAGE)?;
    if cmd == "-h" || cmd == "--help" {
        return Err(USAGE.into());
    }
    let mut a = Args {
        cmd,
        file: String::new(),
        json: false,
        out: None,
        emit_p: None,
        opts: CheckOptions::default(),
    };
    let num = |v: Option<String>, flag: &str| -> Result<usize, String> {
        v.ok_or(format!("{flag} needs a value"))?
            .parse()
            .map_err(|_| format!("{flag} needs a number"))
    };
    let mut workers = None;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => a.json = true,
            "--confirm" => a.opts.confirm = true,
            "--test" => a.opts.test = Some(it.next().ok_or("--test needs a name")?),
            "--schedules" => a.opts.schedules = num(it.next(), "--schedules")?,
            "--max-steps" => a.opts.max_steps = Some(num(it.next(), "--max-steps")?),
            "--seed" => a.opts.seed = num(it.next(), "--seed")? as u32,
            "--workers" => workers = Some(num(it.next(), "--workers")?),
            "--strategy" => {
                a.opts.strategy = it
                    .next()
                    .ok_or("--strategy needs auto, random, pct or pos")?
                    .parse()?
            }
            "--engine" => {
                a.opts.engine = it
                    .next()
                    .ok_or("--engine needs snappea or native")?
                    .parse()?
            }
            "--emit-p" => a.emit_p = Some(it.next().ok_or("--emit-p needs a directory")?),
            "-o" => a.out = Some(it.next().ok_or("-o needs a file")?),
            "-h" | "--help" => return Err(USAGE.into()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}\n\n{USAGE}")),
            s if a.file.is_empty() => a.file = s.to_string(),
            s => return Err(format!("unexpected argument {s}\n\n{USAGE}")),
        }
    }
    if a.file.is_empty() {
        return Err(USAGE.into());
    }
    // The native engine defaults to every core: its result doesn't depend on the worker
    // count. Snap Pea keeps one worker unless asked.
    a.opts.workers = match workers {
        Some(n) => n,
        None if a.opts.engine == check::Engine::Native => 0,
        None => a.opts.workers,
    };
    if a.opts.workers == 0 {
        a.opts.workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
    }
    Ok(a)
}

fn main() -> ExitCode {
    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let color =
        !args.json && std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    match std::panic::catch_unwind(|| run(&args, color)) {
        Ok(code) => ExitCode::from(code),
        Err(_) => {
            eprintln!("tsp: internal error (a bug in tsp; please report it with the model)");
            ExitCode::from(3)
        }
    }
}

/// The model files under `path`: the file itself, or every `.ts` file in a directory tree
/// that imports from "tsp" (skipping `node_modules`, hidden directories and `.d.ts`).
fn model_files(path: &str) -> std::io::Result<Vec<String>> {
    let p = std::path::Path::new(path);
    if !p.is_dir() {
        return Ok(vec![path.to_string()]);
    }
    let mut out = Vec::new();
    let mut stack = vec![p.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                if name != "node_modules" && !name.starts_with('.') {
                    stack.push(path);
                }
            } else if name.ends_with(".ts") && !name.ends_with(".d.ts") {
                let imports_tsp = std::fs::read_to_string(&path)
                    .map(|t| t.contains("from \"tsp\"") || t.contains("from 'tsp'"))
                    .unwrap_or(false);
                if imports_tsp {
                    out.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

fn run(args: &Args, color: bool) -> u8 {
    let files = match model_files(&args.file) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            eprintln!(
                "tsp: no model files (.ts importing from \"tsp\") under {}",
                args.file
            );
            return 2;
        }
        Err(e) => {
            eprintln!("tsp: can't read {}: {e}", args.file);
            return 2;
        }
    };
    if args.cmd == "check" {
        return check_files(args, &files, color);
    }
    if files.len() != 1 {
        eprintln!("tsp {} takes one file", args.cmd);
        return 2;
    }
    run_one(args, &files[0], color)
}

/// `tsp check`: every test in every file. JSON is one report object, or an array of them
/// when the run covers several tests. The exit code is the worst result.
fn check_files(args: &Args, files: &[String], color: bool) -> u8 {
    let mut json = Vec::new();
    let mut code = 0u8;
    let (mut pass, mut bugs, mut errors) = (0, 0, 0);
    for file in files {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("tsp: can't read {file}: {e}");
                code = code.max(2);
                errors += 1;
                continue;
            }
        };
        let lowered = lower::lower(file, &src);
        let Some(l) = lowered.lowered else {
            if args.json {
                json.push(report::diagnostics_json(
                    file,
                    &lowered.index,
                    &lowered.diagnostics,
                ));
            } else {
                for d in &lowered.diagnostics {
                    eprint!("{}", d.render(file, &lowered.index, color));
                }
            }
            code = code.max(2);
            errors += 1;
            continue;
        };
        if let Some(dir) = &args.emit_p {
            if let Err(e) = emit_p(dir, file, &l.p_source) {
                eprintln!("tsp: {e}");
                return 3;
            }
        }
        for r in check::check_all(&l, &args.opts) {
            code = code.max(report::exit_code(&r) as u8);
            match r.status {
                check::Status::Pass => pass += 1,
                check::Status::Bug(_) => bugs += 1,
                check::Status::Error => errors += 1,
            }
            if args.json {
                json.push(report::json(file, &l.index, &r));
            } else {
                if files.len() > 1 {
                    println!("{file}:");
                }
                print!("{}", report::human(file, &l.index, &r, color));
            }
        }
    }
    if args.json {
        let v = if json.len() == 1 {
            json.pop().unwrap()
        } else {
            serde_json::Value::Array(json)
        };
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
    } else if pass + bugs + errors > 1 {
        println!(
            "\n{} tests: {pass} pass, {bugs} bug, {errors} error",
            pass + bugs + errors
        );
    }
    code
}

fn emit_p(dir: &str, file: &str, p: &str) -> Result<(), String> {
    let stem = std::path::Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model");
    let path = std::path::Path::new(dir).join(format!("{stem}.p"));
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&path, p))
        .map_err(|e| format!("can't write {}: {e}", path.display()))
}

fn run_one(args: &Args, file: &str, color: bool) -> u8 {
    let src = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("tsp: can't read {file}: {e}");
            return 2;
        }
    };
    let lowered = lower::lower(file, &src);
    let Some(l) = lowered.lowered else {
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report::diagnostics_json(
                    file,
                    &lowered.index,
                    &lowered.diagnostics
                ))
                .unwrap()
            );
        } else {
            for d in &lowered.diagnostics {
                eprint!("{}", d.render(file, &lowered.index, color));
            }
            eprintln!("{} error(s)", lowered.diagnostics.len());
        }
        return 2;
    };
    if let Some(dir) = &args.emit_p {
        if let Err(e) = emit_p(dir, file, &l.p_source) {
            eprintln!("tsp: {e}");
            return 3;
        }
    }
    match args.cmd.as_str() {
        "lower" => {
            match &args.out {
                Some(o) => {
                    if let Err(e) = std::fs::write(o, &l.p_source) {
                        eprintln!("tsp: can't write {o}: {e}");
                        return 3;
                    }
                }
                None => print!("{}", l.p_source),
            }
            0
        }
        "list-tests" => {
            if args.json {
                let tests: Vec<_> = l
                    .tests
                    .iter()
                    .map(|(n, s)| serde_json::json!({ "name": n, "location": tsp_compiler::diag::Location::from_span(&l.file, &l.index, *s).to_json() }))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&tests).unwrap());
            } else {
                for (n, _) in &l.tests {
                    println!("{n}");
                }
            }
            0
        }
        other => {
            eprintln!("unknown command {other}\n\n{USAGE}");
            2
        }
    }
}
