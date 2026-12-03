//! The P tutorial ports in `examples/tutorials/` give the same results as upstream P,
//! including with upstream's injected faults.

use tsp_compiler::check::{check, Bug, CheckOptions, Status};
use tsp_compiler::lower::lower;

fn source(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/tutorials")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Checks test case `test` of `src`, with the default (auto) strategy.
fn run(name: &str, src: &str, test: &str) -> Status {
    run_for(name, src, test, 5000)
}

/// `run` with a schedule budget.
fn run_for(name: &str, src: &str, test: &str, schedules: usize) -> Status {
    let out = lower(name, src);
    let l = out
        .lowered
        .unwrap_or_else(|| panic!("{name} failed to lower: {:?}", out.diagnostics));
    check(
        &l,
        &CheckOptions {
            test: Some(test.into()),
            schedules,
            workers: 2,
            ..Default::default()
        },
    )
    .status
}

fn passes(name: &str, src: &str, test: &str) {
    let s = run(name, src, test);
    assert!(
        matches!(s, Status::Pass),
        "{name} {test}: expected pass, got {s:?}"
    );
}

fn bug(name: &str, src: &str, test: &str) -> Box<Bug> {
    match run(name, src, test) {
        Status::Bug(b) => b,
        s => panic!("{name} {test}: expected a bug, got {s:?}"),
    }
}

/// Replaces `from` (which must occur once) to inject a fault.
fn inject(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "injection point `{from}`");
    src.replace(from, to)
}

#[test]
fn client_server() {
    let src = source("clientServer.ts");
    for tc in ["tcSingleClient", "tcMultipleClients", "tcAbstractServer"] {
        passes("clientServer.ts", &src, tc);
    }
    // Upstream's injected bug ("hint: bug"): the abstract server rejects a withdrawal that
    // leaves exactly 10.
    let buggy = inject(
        &src,
        "if (balance - wReq.amount >= 10)",
        "if (balance - wReq.amount > 10)",
    );
    let b = bug("clientServer.ts", &buggy, "tcAbstractServer");
    assert_eq!(b.kind, "assertion");
    assert_eq!(b.machine.as_deref(), Some("BankBalanceIsAlwaysCorrect"));
    assert!(
        b.message.contains("Bank must accept the withdraw request"),
        "{}",
        b.message
    );
    // Without upstream's "Hint 3", the single client runs long enough to trip the
    // liveness check, as upstream does.
    let unbounded = inject(
        &src,
        "if (ctx.vars.currentBalance > 10 && ctx.vars.nextReqId < ctx.vars.accountId * 100 + 5)",
        "if (ctx.vars.currentBalance > 10)",
    );
    let b = bug("clientServer.ts", &unbounded, "tcSingleClient");
    assert_eq!(b.kind, "liveness");
    assert_eq!(b.state.as_deref(), Some("PendingReqs"));
}

#[test]
fn two_phase_commit() {
    let src = source("twoPhaseCommit.ts");
    passes("twoPhaseCommit.ts", &src, "tcSingleClientNoFailure");
    let b = bug("twoPhaseCommit.ts", &src, "tcMultipleClientsNoFailure");
    assert_eq!(b.kind, "assertion");
    assert!(
        b.message
            .contains("Record read is not same as what was written"),
        "{}",
        b.message
    );
    // With failures, P 3.1 reports a deadlock: a read sent to a participant that was shut
    // down is never answered, and the client waits in its `receive` forever.
    let b = bug("twoPhaseCommit.ts", &src, "tcMultipleClientsWithFailure");
    assert_eq!(b.kind, "deadlock");
    assert_eq!(b.machine.as_deref(), Some("Client"));
    assert_eq!(b.state.as_deref(), Some("ConfirmTransaction"));
    // Upstream's documented result, from before P checked for deadlocks: the Progress
    // liveness bug. With the read-back skipped, no client waits, and the liveness bug shows.
    let no_wait = inject(
        &src,
        "if (ctx.vars.writeStatus === \"SUCCESS\")",
        "if (ctx.vars.writeStatus === \"TIMEOUT\" && ctx.vars.N < 0)",
    );
    let b = bug(
        "twoPhaseCommit.ts",
        &no_wait,
        "tcMultipleClientsWithFailure",
    );
    assert_eq!(b.kind, "liveness");
    assert_eq!(b.machine.as_deref(), Some("Progress"));
    assert_eq!(b.state.as_deref(), Some("WaitForResponses"));
}

#[test]
fn espresso_machine() {
    let src = source("espressoMachine.ts");
    for tc in [
        "tcSaneUserUsingCoffeeMachine",
        "tcCrazyUserUsingCoffeeMachine",
    ] {
        passes("espressoMachine.ts", &src, tc);
    }
    // The same fault injected into upstream's P fails the same way: brewing without
    // grinding first breaks the modes-of-operation spec.
    let buggy = inject(
        &src,
        r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunGrind"),"#,
        r#"eEspressoButtonPressed: (ctx) => ctx.goto("CoffeeMakerRunEspresso"),"#,
    );
    let b = bug("espressoMachine.ts", &buggy, "tcSaneUserUsingCoffeeMachine");
    assert_eq!(b.kind, "unhandled-event");
    assert_eq!(
        b.machine.as_deref(),
        Some("EspressoMachineModesOfOperation")
    );
    assert_eq!(b.state.as_deref(), Some("Ready"));
    assert!(b.message.contains("eInCoffeeBrewingState"), "{}", b.message);
}

#[test]
fn failure_detector() {
    let src = source("failureDetector.ts");
    let b = bug("failureDetector.ts", &src, "tcTest_FailureDetector");
    assert_eq!(b.kind, "liveness");
    assert_eq!(b.machine.as_deref(), Some("ReliableFailureDetector"));
    assert_eq!(b.state.as_deref(), Some("NodesShutDownButNotDetected"));
}

#[test]
fn raft() {
    let src = source("raft.ts");
    for tc in [
        "oneClientOneServerReliable",
        "oneClientThreeServersReliable",
        "oneClientFiveServersReliable",
        "threeClientsOneServerReliable",
        "twoClientsThreeServersReliable",
    ] {
        let s = run_for("raft.ts", &src, tc, 1000);
        assert!(
            matches!(s, Status::Pass),
            "raft.ts {tc}: expected pass, got {s:?}"
        );
    }
    // With leader crashes and spurious election timeouts, upstream finds a committed entry
    // missing from a new leader's log after a few thousand schedules. The run stops at the
    // first bug, so the large budget only matters when one isn't found.
    for tc in [
        "oneClientThreeServersUnreliable",
        "oneClientFiveServersUnreliable",
        "twoClientsThreeServersUnreliable",
    ] {
        let b = match run_for("raft.ts", &src, tc, 100_000) {
            Status::Bug(b) => b,
            s => panic!("raft.ts {tc}: expected a bug, got {s:?}"),
        };
        assert_eq!(b.kind, "assertion", "{tc}");
        assert_eq!(
            b.machine.as_deref(),
            Some("SafetyLeaderCompleteness"),
            "{tc}"
        );
        assert!(
            b.message
                .contains("was committed before but not in the new leader's log"),
            "{tc}: {}",
            b.message
        );
        // The spec observed the announce in the Leader entry, which the trace locates.
        let announce = b
            .trace
            .iter()
            .rev()
            .find(|s| s.kind == "announce")
            .expect("an announce step");
        assert_eq!(announce.event.as_deref(), Some("eBecomeLeader"), "{tc}");
        assert_eq!(announce.state.as_deref(), Some("Leader"), "{tc}");
        let line = announce.location.as_ref().expect("located").line as usize;
        assert!(
            src.lines()
                .nth(line - 1)
                .unwrap()
                .contains("ctx.announce(\"eBecomeLeader\""),
            "{tc}: announce located at line {line}"
        );
    }
}
