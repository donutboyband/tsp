//! Robustness check: lowers every file listed on stdin and reports panics and diagnostics
//! without a location. Arbitrary TS must be rejected cleanly, never crash.
//!
//!   find ~/code -name '*.ts' | cargo run --release --example corpus
use std::io::BufRead;

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let (mut files, mut panics, mut unlocated, mut accepted) = (0, 0, 0, 0);
    for path in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        files += 1;
        match std::panic::catch_unwind(|| tsp_compiler::lower::lower(&path, &src)) {
            Err(e) => {
                panics += 1;
                let msg = e
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                println!("PANIC {path}: {msg}");
            }
            Ok(out) => {
                if out.lowered.is_some() {
                    accepted += 1;
                    if std::env::var_os("SHOW_ACCEPTED").is_some() {
                        println!("ACCEPTED {path}");
                    }
                }
                for d in out.diagnostics.iter().filter(|d| d.span.is_none()) {
                    unlocated += 1;
                    println!("UNLOCATED {path}: [{}] {}", d.code, d.message);
                }
                // Rendering must not panic either (multi-byte text, spans at EOF, ...).
                for d in &out.diagnostics {
                    let _ = d.render(&path, &out.index, true);
                }
            }
        }
    }
    println!(
        "{files} files, {panics} panics, {unlocated} unlocated diagnostics, {accepted} accepted"
    );
}
