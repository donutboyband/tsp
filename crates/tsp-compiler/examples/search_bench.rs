//! How well the native engine's search finds bugs, over a corpus of injected bugs.
//!
//! ```text
//! cargo run --release --example search_bench -- make-corpus [--per-model 60]
//! cargo run --release --example search_bench -- run [--seeds 20] [--cap 5000]
//! cargo run --release --example search_bench -- confirm [--seeds 5] [--cap 5000]
//!     [--strategy auto|random|pct|pos] [--out results.tsv]
//! (either takes [--threads N] [--max-rss-mb 3000])
//! ```
//!
//! It runs on half the cores (at most 4) by default, and a watchdog exits if the process
//! grows past `--max-rss-mb`: a mutant can make a handler loop or recurse for a long time
//! before the engine's limits stop it.
//!
//! Four bugs (three of them the same Raft bug) are too few to tune a search on: a change
//! that helps them can hurt everything else. `make-corpus` injects small bugs into the
//! tutorials' passing tests (a flipped comparison, `&&` for `||`, an off-by-one, a
//! dropped send, a flipped boolean), keeps the mutants that still lower, and screens each
//! with random, PCT, POS and `auto` schedules. It keeps those that some strategy finds,
//! but not trivially (in the first few schedules every time), and writes
//! `bench/search-corpus.json`. Screening with every strategy keeps the corpus from
//! favoring the one being tuned.
//!
//! `run` checks every corpus mutant, plus the tutorials' hard bugs, over many seeds with
//! one worker each, spread across the cores. It prints a summary and can write one line
//! per run for comparing two builds (`--out`). A run that doesn't find the bug within
//! `--cap` schedules counts as twice the cap in the means.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use serde_json::{json, Value as Json};
use tsp_compiler::check::{check, CheckOptions, Engine, Status, Strategy};
use tsp_compiler::lower::lower;

/// The tutorials' passing tests that mutants run against, one per model.
const TARGETS: [(&str, &str); 4] = [
    ("clientServer.ts", "tcMultipleClients"),
    ("twoPhaseCommit.ts", "tcSingleClientNoFailure"),
    ("espressoMachine.ts", "tcCrazyUserUsingCoffeeMachine"),
    ("raft.ts", "oneClientThreeServersReliable"),
];

/// The tutorials' own bugs that random schedules don't find quickly.
const HARD: [(&str, &str); 4] = [
    ("twoPhaseCommit.ts", "tcMultipleClientsWithFailure"),
    ("raft.ts", "oneClientThreeServersUnreliable"),
    ("raft.ts", "oneClientFiveServersUnreliable"),
    ("raft.ts", "twoClientsThreeServersUnreliable"),
];

/// Text replacements a mutant makes once. A replacement must keep the model in the TS
/// subset; the ones that don't are dropped when they fail to lower.
const OPS: [(&str, &str); 12] = [
    (" === ", " !== "),
    (" !== ", " === "),
    (" < ", " <= "),
    (" <= ", " < "),
    (" > ", " >= "),
    (" >= ", " > "),
    (" && ", " || "),
    (" || ", " && "),
    (" + 1", " + 2"),
    (" - 1", ""),
    ("true", "false"),
    ("false", "true"),
];

/// Screening: seeds and schedules per strategy.
const SCREEN_SEEDS: u32 = 2;
const SCREEN_CAP: usize = 3000;
/// A mutant every screening run finds within this many schedules is too easy to tell
/// strategies apart.
const TRIVIAL: usize = 5;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tutorial(name: &str) -> String {
    std::fs::read_to_string(root().join("examples/tutorials").join(name)).expect("tutorial")
}

#[derive(Clone)]
struct Mutant {
    model: String,
    test: String,
    offset: usize,
    from: String,
    to: String,
    line: usize,
}

impl Mutant {
    fn source(&self, src: &str) -> String {
        assert!(
            src[self.offset..].starts_with(&self.from),
            "{}:{} no longer has `{}`: remake the corpus",
            self.model,
            self.line,
            self.from
        );
        format!(
            "{}{}{}",
            &src[..self.offset],
            self.to,
            &src[self.offset + self.from.len()..]
        )
    }

    fn name(&self) -> String {
        format!(
            "{}:{} `{}`→`{}`",
            self.model,
            self.line,
            self.from.trim(),
            self.to.trim()
        )
    }

    fn json(&self) -> Json {
        json!({"model": self.model, "test": self.test, "offset": self.offset,
               "from": self.from, "to": self.to, "line": self.line})
    }

    fn from_json(j: &Json) -> Mutant {
        let s = |k: &str| j[k].as_str().expect(k).to_string();
        let n = |k: &str| j[k].as_u64().expect(k) as usize;
        Mutant {
            model: s("model"),
            test: s("test"),
            offset: n("offset"),
            from: s("from"),
            to: s("to"),
            line: n("line"),
        }
    }
}

/// Every place `OPS` and dropping a one-line send can apply in the machines of `src`
/// (after the first `machine(`), in source order.
fn candidates(model: &str, test: &str, src: &str) -> Vec<Mutant> {
    let start = src.find("machine(").unwrap_or(0);
    let mut out = Vec::new();
    let line_of = |i: usize| src[..i].matches('\n').count() + 1;
    for (from, to) in OPS {
        let mut i = start;
        while let Some(k) = src[i..].find(from) {
            let at = i + k;
            i = at + from.len();
            let after = src[i..].chars().next().unwrap_or(' ');
            let before = src[..at].chars().last().unwrap_or(' ');
            // Whole numbers and words only: `+ 1` but not `+ 10`, `true` but not `istrue`.
            if after.is_ascii_alphanumeric() || after == '_' {
                continue;
            }
            if from.starts_with(|c: char| c.is_alphabetic())
                && (before.is_ascii_alphanumeric() || before == '_' || before == '"')
            {
                continue;
            }
            let line = line_of(at);
            let text = src.lines().nth(line - 1).unwrap_or("").trim_start();
            if text.starts_with("//") || text.starts_with('*') {
                continue;
            }
            out.push(Mutant {
                model: model.into(),
                test: test.into(),
                offset: at,
                from: from.into(),
                to: to.into(),
                line,
            });
        }
    }
    let mut at = 0;
    for l in src.split_inclusive('\n') {
        let t = l.trim();
        if at >= start && t.starts_with("ctx.send(") && t.ends_with(");") {
            let k = at + l.find("ctx.send(").expect("send");
            out.push(Mutant {
                model: model.into(),
                test: test.into(),
                offset: k,
                from: t.into(),
                to: String::new(),
                line: line_of(k),
            });
        }
        at += l.len();
    }
    out.sort_by_key(|m| m.offset);
    out
}

/// Runs `src`'s `test` with one worker; the schedules to the bug, or `None`.
fn find(src: &str, test: &str, strategy: Strategy, seed: u32, cap: usize) -> (Option<usize>, u128) {
    let out = lower("model.ts", src);
    let Some(l) = out.lowered else {
        return (None, 0);
    };
    let r = check(
        &l,
        &CheckOptions {
            test: Some(test.into()),
            schedules: cap,
            seed,
            workers: 1,
            strategy,
            engine: Engine::Native,
            ..Default::default()
        },
    );
    match r.status {
        Status::Bug(_) => (Some(r.schedules), r.duration_ms),
        _ => (None, r.duration_ms),
    }
}

/// Threads `parallel` uses.
static THREADS: AtomicUsize = AtomicUsize::new(0);

fn threads() -> usize {
    match THREADS.load(Ordering::Relaxed) {
        0 => (std::thread::available_parallelism().map_or(2, |n| n.get()) / 2).clamp(1, 4),
        n => n,
    }
}

/// Exits the process if its resident memory passes `mb` megabytes, checked each second.
fn watchdog(mb: u64) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output();
        let kb: u64 = out
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if kb / 1024 > mb {
            eprintln!(
                "search_bench: using {} MB, over --max-rss-mb {mb}; stopping",
                kb / 1024
            );
            std::process::exit(2);
        }
    });
}

/// Runs `jobs` on [`threads`] threads, in any order; results by job index.
fn parallel<J: Sync, T: Send>(jobs: &[J], f: impl Fn(&J) -> T + Sync) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<T>>> = Mutex::new((0..jobs.len()).map(|_| None).collect());
    let n = threads();
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs.len() {
                    break;
                }
                let r = f(&jobs[i]);
                out.lock().unwrap()[i] = Some(r);
            });
        }
    });
    out.into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("ran"))
        .collect()
}

/// A small deterministic shuffle, to sample candidates evenly across a model.
fn sample<T: Clone>(xs: &[T], n: usize) -> Vec<T> {
    if xs.len() <= n {
        return xs.to_vec();
    }
    let mut idx: Vec<usize> = (0..xs.len()).collect();
    let mut s: u64 = 0x2545_F491_4F6C_DD1D;
    for i in (1..idx.len()).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        idx.swap(i, (s % (i as u64 + 1)) as usize);
    }
    let mut keep: Vec<usize> = idx[..n].to_vec();
    keep.sort_unstable();
    keep.into_iter().map(|i| xs[i].clone()).collect()
}

fn make_corpus(per_model: usize) {
    let mut cands = Vec::new();
    for (model, test) in TARGETS {
        let src = tutorial(model);
        let all: Vec<Mutant> = candidates(model, test, &src)
            .into_iter()
            .filter(|m| lower("model.ts", &m.source(&src)).lowered.is_some())
            .collect();
        eprintln!("{model}: {} mutants lower", all.len());
        cands.extend(sample(&all, per_model));
    }
    let strategies = [
        Strategy::Random,
        Strategy::Pct,
        Strategy::Pos,
        Strategy::Auto,
    ];
    let jobs: Vec<(usize, Strategy, u32)> = (0..cands.len())
        .flat_map(|i| {
            strategies
                .iter()
                .flat_map(move |&s| (1..=SCREEN_SEEDS).map(move |seed| (i, s, seed)))
        })
        .collect();
    eprintln!("screening {} mutants in {} runs", cands.len(), jobs.len());
    let found = parallel(&jobs, |&(i, s, seed)| {
        let m = &cands[i];
        find(&m.source(&tutorial(&m.model)), &m.test, s, seed, SCREEN_CAP).0
    });
    let mut keep = Vec::new();
    for (i, m) in cands.iter().enumerate() {
        let runs: Vec<Option<usize>> = jobs
            .iter()
            .zip(&found)
            .filter(|((j, _, _), _)| *j == i)
            .map(|(_, f)| *f)
            .collect();
        let hits = runs.iter().flatten().count();
        let trivial = runs.iter().all(|f| matches!(f, Some(n) if *n <= TRIVIAL));
        let verdict = if hits == 0 {
            "never found"
        } else if trivial {
            "trivial"
        } else {
            keep.push(m.clone());
            "kept"
        };
        eprintln!("{verdict:12} {} {:?}", m.name(), runs);
    }
    let out = root().join("bench/search-corpus.json");
    let j = json!({
        "note": "Injected bugs for search_bench; regenerate with `make-corpus` after editing a tutorial.",
        "mutants": keep.iter().map(Mutant::json).collect::<Vec<_>>(),
    });
    std::fs::write(&out, serde_json::to_string_pretty(&j).unwrap() + "\n").expect("write");
    eprintln!(
        "kept {} of {} in {}",
        keep.len(),
        cands.len(),
        out.display()
    );
}

struct Case {
    name: String,
    src: String,
    test: String,
    hard: bool,
}

fn median(xs: &mut [f64]) -> f64 {
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = xs.len();
    if n == 0 {
        return f64::NAN;
    }
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn geomean(xs: &[f64]) -> f64 {
    (xs.iter().map(|x| x.max(1.0).ln()).sum::<f64>() / xs.len() as f64).exp()
}

/// Every corpus mutant, then the tutorials' hard bugs.
fn cases() -> Vec<Case> {
    let corpus: Json = serde_json::from_str(
        &std::fs::read_to_string(root().join("bench/search-corpus.json")).expect("corpus"),
    )
    .expect("json");
    let mut cases: Vec<Case> = corpus["mutants"]
        .as_array()
        .expect("mutants")
        .iter()
        .map(|j| {
            let m = Mutant::from_json(j);
            Case {
                name: m.name(),
                src: m.source(&tutorial(&m.model)),
                test: m.test.clone(),
                hard: false,
            }
        })
        .collect();
    for (model, test) in HARD {
        cases.push(Case {
            name: format!("{model} {test}"),
            src: tutorial(model),
            test: test.into(),
            hard: true,
        });
    }
    cases
}

fn run(seeds: u32, cap: usize, strategy: Strategy, out: Option<String>) {
    let cases = cases();
    let jobs: Vec<(usize, u32)> = (0..cases.len())
        .flat_map(|i| (1..=seeds).map(move |s| (i, s)))
        .collect();
    let t = std::time::Instant::now();
    let res = parallel(&jobs, |&(i, seed)| {
        find(&cases[i].src, &cases[i].test, strategy, seed, cap)
    });
    let wall = t.elapsed();
    if let Some(p) = &out {
        let mut s = String::from("case\tseed\tschedules\tms\n");
        for ((i, seed), (f, ms)) in jobs.iter().zip(&res) {
            let n = f.map_or("-".into(), |n| n.to_string());
            s += &format!("{}\t{seed}\t{n}\t{ms}\n", cases[*i].name);
        }
        std::fs::write(p, s).expect("write");
    }
    println!("| Case | found | median schedules | p90 schedules | median ms |");
    println!("|---|---|---|---|---|");
    let (mut gm_sch, mut gm_ms, mut found_all, mut runs_all) = (vec![], vec![], 0, 0);
    let (mut gm_hard, mut found_hard) = (vec![], 0);
    for (i, c) in cases.iter().enumerate() {
        let rs: Vec<&(Option<usize>, u128)> = jobs
            .iter()
            .zip(&res)
            .filter(|((j, _), _)| *j == i)
            .map(|(_, r)| r)
            .collect();
        let found = rs.iter().filter(|r| r.0.is_some()).count();
        // A miss counts as twice the cap: it took at least the cap, and likely far more.
        let mut sch: Vec<f64> = rs
            .iter()
            .map(|r| r.0.map_or(2.0 * cap as f64, |n| n as f64))
            .collect();
        let mut ms: Vec<f64> = rs.iter().map(|r| r.1 as f64).collect();
        let med = median(&mut sch.clone());
        sch.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p90 = sch[((sch.len() as f64 * 0.9).ceil() as usize).saturating_sub(1)];
        let med_ms = median(&mut ms);
        let fmt = |x: f64| {
            if x > cap as f64 {
                "miss".to_string()
            } else {
                format!("{x:.0}")
            }
        };
        println!(
            "| {}{} | {found}/{} | {} | {} | {med_ms:.0} |",
            if c.hard { "**hard** " } else { "" },
            c.name,
            rs.len(),
            fmt(med),
            fmt(p90)
        );
        if c.hard {
            gm_hard.push(med);
            found_hard += found;
        } else {
            gm_sch.push(med);
            gm_ms.push(med_ms);
            found_all += found;
            runs_all += rs.len();
        }
    }
    let nh = HARD.len() * seeds as usize;
    println!();
    println!(
        "Corpus ({} mutants): found {found_all}/{runs_all}; geometric mean of median schedules {:.1}, of median ms {:.1}.",
        gm_sch.len(),
        geomean(&gm_sch),
        geomean(&gm_ms)
    );
    println!(
        "Hard bugs: found {found_hard}/{nh}; geometric mean of median schedules {:.1}.",
        geomean(&gm_hard)
    );
    println!(
        "{seeds} seeds, at most {cap} schedules, one worker per run; {:.0} s on {} threads.",
        wall.as_secs_f64(),
        threads()
    );
}

/// Checks each case with the native engine's `auto` over `seeds` seeds, replays every bug
/// found on Snap Pea (`--confirm`), and tallies what Snap Pea made of it.
fn confirm(seeds: u32, cap: usize) {
    let cases = cases();
    let jobs: Vec<(usize, u32)> = (0..cases.len())
        .flat_map(|i| (1..=seeds).map(move |s| (i, s)))
        .collect();
    let res = parallel(&jobs, |&(i, seed)| {
        let out = lower("model.ts", &cases[i].src);
        let l = out.lowered?;
        let r = check(
            &l,
            &CheckOptions {
                test: Some(cases[i].test.clone()),
                schedules: cap,
                seed,
                workers: 1,
                engine: Engine::Native,
                confirm: true,
                ..Default::default()
            },
        );
        match r.status {
            Status::Bug(b) => b.confirmation,
            _ => None,
        }
    });
    println!("| Case | bugs | confirmed | not confirmed: first note |");
    println!("|---|---|---|---|");
    let (mut bugs, mut ok) = (0, 0);
    let mut why: std::collections::BTreeMap<String, usize> = Default::default();
    for (i, c) in cases.iter().enumerate() {
        let rs: Vec<_> = jobs
            .iter()
            .zip(&res)
            .filter(|((j, _), _)| *j == i)
            .filter_map(|(_, r)| r.as_ref())
            .collect();
        let yes = rs.iter().filter(|c| c.confirmed).count();
        let first = rs
            .iter()
            .find(|c| !c.confirmed)
            .map_or("", |c| c.note.as_str());
        for c in rs.iter().filter(|c| !c.confirmed) {
            // Group notes by their start, before any step numbers.
            let key: String = c
                .note
                .split(|ch: char| ch.is_ascii_digit())
                .next()
                .unwrap_or("")
                .into();
            *why.entry(key).or_default() += 1;
        }
        println!("| {} | {} | {yes} | {first} |", c.name, rs.len());
        bugs += rs.len();
        ok += yes;
    }
    println!("\nConfirmed {ok} of {bugs} bugs ({seeds} seeds, at most {cap} schedules).");
    for (k, n) in why {
        println!("- {n}: {k}…");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    if let Some(n) = flag("--threads") {
        THREADS.store(n.parse().unwrap(), Ordering::Relaxed);
    }
    watchdog(flag("--max-rss-mb").map_or(3000, |v| v.parse().unwrap()));
    match args.first().map(String::as_str) {
        Some("make-corpus") => make_corpus(flag("--per-model").map_or(60, |v| v.parse().unwrap())),
        Some("confirm") => confirm(
            flag("--seeds").map_or(5, |v| v.parse().unwrap()),
            flag("--cap").map_or(5000, |v| v.parse().unwrap()),
        ),
        Some("run") => run(
            flag("--seeds").map_or(20, |v| v.parse().unwrap()),
            flag("--cap").map_or(5000, |v| v.parse().unwrap()),
            flag("--strategy").map_or(Strategy::Auto, |v| v.parse().unwrap()),
            flag("--out"),
        ),
        _ => eprintln!("usage: search_bench make-corpus [--per-model 60] | run [--seeds 20] [--cap 5000] [--strategy auto] [--out file.tsv] | confirm [--seeds 5] [--cap 5000]"),
    }
}
