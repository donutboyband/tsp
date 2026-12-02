//! M0 spike: run a hand-written .p file through snappea's sema and checker.
use snappea::checker::engine::{Checker, CheckerOptions};

fn main() {
    let path = std::env::args().nth(1).expect("usage: spike <file.p>");
    let src = std::fs::read_to_string(&path).unwrap();
    let src = if path.ends_with(".ts") {
        tsp_compiler::lower::lower(&path, &src)
            .lowered
            .expect("lowers")
            .p_source
    } else {
        src
    };
    let mut sm = snappea::syntax::SourceMap::new();
    sm.add(&path, &src);
    let analysis = match snappea::sema::compile(&sm, &snappea::sema::Options::default()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("compile error: {e:?}");
            std::process::exit(2)
        }
    };
    let tc = analysis
        .program
        .test_cases()
        .into_iter()
        .next()
        .expect("a test case");
    let checker = Checker::new(&analysis.program);
    let opts = CheckerOptions {
        iterations: 1000,
        seed: 42,
        json_trace: true,
        ..Default::default()
    };
    let r = checker
        .check(&tc, &opts, &mut Vec::<String>::new())
        .unwrap();
    println!(
        "bugs={} reports={:?} ids={:?}",
        r.report.num_bugs, r.report.bug_reports, r.report.bug_identities
    );
    if let Some(t) = r.json_trace {
        println!("{t}");
    }
}
