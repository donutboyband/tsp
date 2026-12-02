// Hand-written P for the KYC example (M0 spike). The TS port lowers to an equivalent model.
enum Status { Pending, Approved, Rejected }

event VerifyReq: (appId: int, replyTo: machine);
event VerifyResult: (appId: int, passed: bool);
event StartTimer: (replyTo: machine, appId: int);
event Timeout: (appId: int);
event AppApproved: (appId: int);

machine Application {
  var appId: int;
  var vendor: machine;
  var timer: machine;
  var status: Status;

  start state Init {
    entry (init: (vendor: machine, timer: machine)) {
      appId = 1;
      status = Pending;
      vendor = init.vendor;
      timer = init.timer;
      goto Submitted;
    }
  }
  state Submitted {
    entry {
      send vendor, VerifyReq, (appId = appId, replyTo = this);
      send timer, StartTimer, (replyTo = this, appId = appId);
      goto AwaitingKyc;
    }
  }
  state AwaitingKyc {
    on VerifyResult do (e: (appId: int, passed: bool)) {
      if (e.passed) { goto Approved; } else { goto Rejected; }
    }
    on Timeout do { goto Rejected; }
  }
  state Approved {
    entry { status = Approved; announce AppApproved, (appId = appId,); }
    ignore Timeout;
  }
  state Rejected {
    entry { status = Rejected; }
    ignore VerifyResult, Timeout;
  }
}

machine FlakyVendor {
  start state Ready {
    on VerifyReq do (e: (appId: int, replyTo: machine)) {
      if ($) {
        send e.replyTo, VerifyResult, (appId = e.appId, passed = $);
      }
    }
  }
}

machine Timer {
  start state Idle {
    on StartTimer do (e: (replyTo: machine, appId: int)) {
      send e.replyTo, Timeout, (appId = e.appId,);
    }
  }
}

machine Driver {
  start state Start {
    entry {
      var v: machine;
      var t: machine;
      v = new FlakyVendor();
      t = new Timer();
      new Application((vendor = v, timer = t));
    }
  }
}

spec NeverApproveWithoutPass observes VerifyResult, AppApproved {
  var passed: map[int, bool];
  start state Watching {
    on VerifyResult do (e: (appId: int, passed: bool)) { passed[e.appId] = e.passed; }
    on AppApproved do (e: (appId: int)) {
      assert e.appId in passed && passed[e.appId], format("app {0} approved without a passing check", e.appId);
    }
  }
}

test tcMain [main = Driver]: assert NeverApproveWithoutPass in { Driver, Application, FlakyVendor, Timer };
