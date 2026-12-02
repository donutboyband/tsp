// Port of the P tutorial "6_Raft" (https://github.com/p-org/P, Tutorial/6_Raft).
// Copyright (c) 2015 P Developers, MIT License (see LICENSE-P.txt). Changes from upstream:
// - Events whose payload was a bare machine carry an object ({ server } or { client }).
// - Server functions are ctx helpers. `becomeFollower` and `reset` ended in a goto, so the
//   handlers that called them do the goto. `broadcastRequest` (an `event`/`any` pair) is a
//   loop in the Candidate entry, its only caller.
// - Every Timer upstream fires eHeartbeatTimeout, so the Timer sends it directly instead of
//   storing an `event` value. Its pass-through Init state is gone.
// - The no-op `printLog`, `termsOfLog` (used only by printLog), the unused `role`,
//   `candidateRoundMap` and `requestResultMap` vars and the unused IsPut/TermLT-style
//   wrappers are dropped. P's seq insert is `insertAt`.
// Upstream's result, which `tests/tutorials.rs` checks: the five *Reliable tests pass, and the
// three *Unreliable tests (leader crashes and spurious election timeouts) fail
// SafetyLeaderCompleteness: an entry committed in an earlier term is missing from a new
// leader's log.
import {
  events,
  machine,
  spec,
  test,
  add,
  append,
  getOr,
  put,
  remove,
  type MachineCtx,
  type MachineId,
  type SpecMachineCtx,
} from "tsp";

// ---- Types (Application.p, Client.p, Server.p) ----------------------------------------

type Op = "PUT" | "GET";
type Command = { op: Op; key: number; value: number };
type KVStore = ReadonlyMap<number, number>;
type Result = { success: boolean; value: number };
type ExecutionResult = { newState: KVStore; result: Result };

type LogEntry = { term: number; key: number; value: number; client: MachineId; transId: number };
type Log = ReadonlyArray<LogEntry>;

type PutReq = { transId: number; client: MachineId; key: number; value: number; sender: MachineId };
type GetReq = { transId: number; client: MachineId; key: number; sender: MachineId };
type RaftPutResp = { sender: MachineId; client: MachineId; transId: number; key: number };
type RaftGetResp = { sender: MachineId; client: MachineId; success: boolean; transId: number; value: number };
type RequestVote = { term: number; candidate: MachineId; lastLogIndex: number; lastLogTerm: number };
type RequestVoteReply = { sender: MachineId; term: number; voteGranted: boolean };
type AppendEntries = {
  term: number;
  leader: MachineId;
  prevLogIndex: number;
  prevLogTerm: number;
  entries: Log;
  leaderCommit: number;
};
type AppendEntriesReply = { sender: MachineId; term: number; success: boolean; matchedIndex: number };
type BecomeLeader = { term: number; leader: MachineId; log: Log; commitIndex: number };
type RequestMeta = { client: MachineId; transId: number };

export const E = events<{
  // Client.p
  eClientPutRequest: PutReq;
  eClientGetRequest: GetReq;
  eClientWaitingResponse: RequestMeta;
  eClientGotResponse: RequestMeta;
  eClientFinishedMonitor: { client: MachineId };
  eClientFinished: { client: MachineId };
  // Server.p
  eRaftPutResponse: RaftPutResp;
  eRaftGetResponse: RaftGetResp;
  ePutReq: { client: MachineId; transId: number; key: number; value: number };
  eGetReq: { client: MachineId; transId: number; key: number };
  ePutResp: { client: MachineId; transId: number; key: number; value: number };
  eGetResp: { client: MachineId; transId: number; success: boolean; key: number; value: number };
  eServerInit: { myId: number; cluster: ReadonlySet<MachineId>; viewServer: MachineId };
  eRequestVote: RequestVote;
  eRequestVoteReply: RequestVoteReply;
  eAppendEntries: AppendEntries;
  eAppendEntriesReply: AppendEntriesReply;
  eReset: void;
  eViewChangedFollower: { server: MachineId };
  eViewChangedLeader: { server: MachineId };
  eViewChangedCandidate: { server: MachineId };
  // View.p
  eShutdown: void;
  eNotifyLog: { timestamp: number; server: MachineId; log: Log };
  // PSpec
  eBecomeLeader: BecomeLeader;
  eEntryApplied: { logIndex: number; term: number; key: number; value: number; transId: number; client: MachineId };
  // RaftTests.p
  eRaftConfig: { quorumSize: number };
  // Timer.p
  eStartTimer: void;
  eElectionTimeout: void;
  eHeartbeatTimeout: void;
  eCancelTimer: void;
  eTick: void;
}>();

type Ev = typeof E;
type AnyCtx = MachineCtx<Ev, {}, string>;

// ---- Application.p and Utils.p ----------------------------------------------------------

function executeGet(store: KVStore, key: number): ExecutionResult {
  if (!store.has(key)) {
    return { newState: store, result: { success: false, value: -1 } };
  }
  return { newState: store, result: { success: true, value: store.get(key)! } };
}

function executePut(store: KVStore, key: number, value: number): ExecutionResult {
  return { newState: put(store, key, value), result: { success: true, value: -1 } };
}

function lastLogIndex(log: Log): number {
  return log.length - 1;
}

function getLogTerm(log: Log, index: number): number {
  if (index < 0 || index >= log.length) {
    return 0;
  }
  return log[index].term;
}

function lastLogTerm(log: Log): number {
  if (log.length === 0) {
    return 0;
  }
  return log[log.length - 1].term;
}

function max(a: number, b: number): number {
  return a > b ? a : b;
}

function min(a: number, b: number): number {
  return a < b ? a : b;
}

// `m` with every server but `self` mapped to `value`.
function fillMap(
  self: MachineId,
  m: ReadonlyMap<MachineId, number>,
  servers: ReadonlySet<MachineId>,
  value: number,
): ReadonlyMap<MachineId, number> {
  let out = m;
  for (const server of servers) {
    if (server !== self) {
      out = put(out, server, value);
    }
  }
  return out;
}

// P's `xs += (k, e)`: inserts `e` before index `k` (k may equal the length). Reading
// `xs[i]` for i < k fails the run when k is past the end, as P's insert does.
function insertAt(xs: Log, k: number, e: LogEntry): Log {
  let out: Log = [];
  let i = 0;
  while (i < k) {
    out = append(out, xs[i]);
    i = i + 1;
  }
  out = append(out, e);
  while (i < xs.length) {
    out = append(out, xs[i]);
    i = i + 1;
  }
  return out;
}

// ---- Timer (Timer.p) ----------------------------------------------------------------------

type TimerVars = { holder: MachineId | null };
type TimerState = "TimerIdle" | "TimerTick" | "TimerShutdown";
type TimerCtx = MachineCtx<Ev, TimerVars, TimerState>;

// Times out nondeterministically. Returns true when it fired.
function checkTick(ctx: TimerCtx): boolean {
  if (ctx.chooseBool()) {
    ctx.send(ctx.vars.holder!, "eHeartbeatTimeout");
    return true;
  }
  ctx.send(ctx.self, "eTick");
  return false;
}

export const Timer = machine(E)<TimerVars, TimerState>({
  vars: { holder: null },
  initial: "TimerIdle",
  states: {
    TimerIdle: {
      on: {
        eStartTimer: (ctx) => ctx.goto("TimerTick"),
        eShutdown: (ctx) => ctx.goto("TimerShutdown"),
      },
      ignore: ["eCancelTimer", "eTick"],
    },
    TimerTick: {
      entry: (ctx) => {
        if (checkTick(ctx)) {
          ctx.goto("TimerIdle");
        }
      },
      on: {
        eTick: (ctx) => {
          if (checkTick(ctx)) {
            ctx.goto("TimerIdle");
          }
        },
        eShutdown: (ctx) => ctx.goto("TimerShutdown"),
        eCancelTimer: (ctx) => ctx.goto("TimerIdle"),
      },
      ignore: ["eStartTimer"],
    },
    TimerShutdown: {
      ignore: ["eStartTimer", "eCancelTimer", "eTick"],
    },
  },
});

// ---- Client (Client.p) --------------------------------------------------------------------

type ClientVars = {
  worklist: ReadonlyArray<Command>;
  servers: ReadonlySet<MachineId>;
  view: MachineId | null;
  ptr: number;
  tId: number;
  retries: number;
  currentCmd: Command;
  timer: MachineId | null;
};
type ClientState = "Init" | "SendOne" | "WaitForResponse" | "Done";
type ClientCtx = MachineCtx<Ev, ClientVars, ClientState>;

function broadcastToCluster(ctx: ClientCtx) {
  const cmd = ctx.vars.currentCmd;
  for (const s of ctx.vars.servers) {
    if (cmd.op === "GET") {
      ctx.send(s, "eClientGetRequest", { transId: ctx.vars.tId, client: ctx.self, key: cmd.key, sender: ctx.self });
    } else {
      ctx.send(s, "eClientPutRequest", {
        transId: ctx.vars.tId,
        client: ctx.self,
        key: cmd.key,
        value: cmd.value,
        sender: ctx.self,
      });
    }
  }
}

// Returns true when the response is for the current command.
function handleResponse(ctx: ClientCtx, responseTransId: number): boolean {
  if (responseTransId === ctx.vars.tId) {
    ctx.announce("eClientGotResponse", { client: ctx.self, transId: ctx.vars.tId });
    ctx.update({ retries: 0 });
    return true;
  }
  return false;
}

// Sends its commands one at a time, and retries every 200 timeouts until it gets a response.
export const Client = machine(E)<ClientVars, ClientState>({
  vars: {
    worklist: [],
    servers: new Set(),
    view: null,
    ptr: 0,
    tId: 0,
    retries: 0,
    currentCmd: { op: "PUT", key: 0, value: 0 },
    timer: null,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        ctx.update({ timer: ctx.new(Timer, { holder: ctx.self }) });
        ctx.goto("SendOne");
      },
    },
    SendOne: {
      entry: (ctx) => {
        if (ctx.vars.worklist.length === ctx.vars.ptr) {
          ctx.goto("Done");
        }
        ctx.update({
          currentCmd: ctx.vars.worklist[ctx.vars.ptr],
          ptr: ctx.vars.ptr + 1,
          tId: ctx.vars.tId + 1,
        });
        broadcastToCluster(ctx);
        ctx.goto("WaitForResponse");
      },
    },
    WaitForResponse: {
      entry: (ctx) => {
        ctx.announce("eClientWaitingResponse", { client: ctx.self, transId: ctx.vars.tId });
        ctx.send(ctx.vars.timer!, "eStartTimer");
        ctx.update({ retries: 0 });
      },
      on: {
        eHeartbeatTimeout: (ctx) => {
          if (ctx.vars.retries % 200 === 0) {
            broadcastToCluster(ctx);
          }
          ctx.update({ retries: ctx.vars.retries + 1 });
          ctx.send(ctx.vars.timer!, "eStartTimer");
        },
        eRaftGetResponse: (ctx, resp) => {
          if (handleResponse(ctx, resp.transId)) {
            ctx.goto("SendOne");
          }
        },
        eRaftPutResponse: (ctx, resp) => {
          if (handleResponse(ctx, resp.transId)) {
            ctx.goto("SendOne");
          }
        },
      },
    },
    Done: {
      entry: (ctx) => {
        ctx.announce("eClientFinishedMonitor", { client: ctx.self });
        ctx.send(ctx.vars.view!, "eClientFinished", { client: ctx.self });
      },
      ignore: ["eRaftGetResponse", "eRaftPutResponse", "eHeartbeatTimeout"],
    },
  },
});

// ---- Server (Server.p) --------------------------------------------------------------------

type ServerVars = {
  serverId: number;
  kvStore: KVStore;
  leader: MachineId | null;
  clusterSize: number;
  peers: ReadonlySet<MachineId>;
  viewServer: MachineId | null;
  nextIndex: ReadonlyMap<MachineId, number>;
  matchIndex: ReadonlyMap<MachineId, number>;
  currentTerm: number;
  logs: Log;
  votedFor: MachineId | null;
  votesReceived: ReadonlySet<MachineId>;
  commitIndex: number;
  lastApplied: number;
  logNotifyTimestamp: number;
  requestSeqNum: number;
  clientPutRequestQueue: ReadonlyArray<{ seqNum: number; payload: PutReq }>;
  clientGetRequestQueue: ReadonlyArray<{ seqNum: number; payload: GetReq }>;
  clientPutRequestCache: ReadonlyMap<MachineId, ReadonlyMap<number, RaftPutResp>>;
  clientGetRequestCache: ReadonlyMap<MachineId, ReadonlyMap<number, RaftGetResp>>;
};
type ServerState = "Init" | "Follower" | "Candidate" | "Leader" | "FinishedServing";
type ServerCtx = MachineCtx<Ev, ServerVars, ServerState>;

function forwardedPutRequest(req: PutReq, self: MachineId): PutReq {
  return { transId: req.transId, client: req.client, key: req.key, value: req.value, sender: self };
}

function forwardedGetRequest(req: GetReq, self: MachineId): GetReq {
  return { transId: req.transId, client: req.client, key: req.key, sender: self };
}

// Is a log ending at (lastIndex, lastTerm) at least as up to date as `logs`?
function logUpToDateCheck(logs: Log, lastIndex: number, lastTerm: number): boolean {
  if (lastTerm > lastLogTerm(logs)) {
    return true;
  }
  if (lastTerm < lastLogTerm(logs)) {
    return false;
  }
  return lastIndex >= lastLogIndex(logs);
}

function drainRequestQueuesTo(ctx: ServerCtx, target: MachineId) {
  while (ctx.vars.clientPutRequestQueue.length > 0 || ctx.vars.clientGetRequestQueue.length > 0) {
    const putFirst =
      ctx.vars.clientGetRequestQueue.length === 0 ||
      (ctx.vars.clientPutRequestQueue.length > 0 &&
        ctx.vars.clientPutRequestQueue[0].seqNum < ctx.vars.clientGetRequestQueue[0].seqNum);
    if (putFirst) {
      ctx.send(target, "eClientPutRequest", forwardedPutRequest(ctx.vars.clientPutRequestQueue[0].payload, ctx.self));
      ctx.update({ clientPutRequestQueue: remove(ctx.vars.clientPutRequestQueue, 0) });
    } else {
      ctx.send(target, "eClientGetRequest", forwardedGetRequest(ctx.vars.clientGetRequestQueue[0].payload, ctx.self));
      ctx.update({ clientGetRequestQueue: remove(ctx.vars.clientGetRequestQueue, 0) });
    }
  }
}

function queuePut(ctx: ServerCtx, payload: PutReq) {
  ctx.update({
    clientPutRequestQueue: append(ctx.vars.clientPutRequestQueue, { seqNum: ctx.vars.requestSeqNum, payload }),
    requestSeqNum: ctx.vars.requestSeqNum + 1,
  });
}

function respondOrForwardPut(ctx: ServerCtx, payload: PutReq) {
  if (checkClientRequestCache(ctx, payload.client, payload.transId)) {
    return;
  }
  if (ctx.vars.leader !== null) {
    ctx.send(ctx.vars.leader!, "eClientPutRequest", forwardedPutRequest(payload, ctx.self));
  } else {
    queuePut(ctx, payload);
  }
}

function respondOrForwardGet(ctx: ServerCtx, payload: GetReq) {
  if (checkClientRequestCache(ctx, payload.client, payload.transId)) {
    return;
  }
  if (ctx.vars.leader !== null) {
    ctx.send(ctx.vars.leader!, "eClientGetRequest", forwardedGetRequest(payload, ctx.self));
  } else {
    ctx.update({
      clientGetRequestQueue: append(ctx.vars.clientGetRequestQueue, { seqNum: ctx.vars.requestSeqNum, payload }),
      requestSeqNum: ctx.vars.requestSeqNum + 1,
    });
  }
}

function handleRequestVote(ctx: ServerCtx, req: RequestVote) {
  ctx.update({ leader: null });
  if (req.term < ctx.vars.currentTerm) {
    // reject a vote with a smaller term
    ctx.send(req.candidate, "eRequestVoteReply", { sender: ctx.self, term: ctx.vars.currentTerm, voteGranted: false });
  } else {
    updateTermAndVote(ctx, req.term);
    // grant the vote if we haven't voted for someone else and the log is up to date
    if (
      (ctx.vars.votedFor === null || ctx.vars.votedFor === req.candidate) &&
      logUpToDateCheck(ctx.vars.logs, req.lastLogIndex, req.lastLogTerm)
    ) {
      ctx.update({ votedFor: req.candidate });
      ctx.send(req.candidate, "eRequestVoteReply", { sender: ctx.self, term: ctx.vars.currentTerm, voteGranted: true });
    } else {
      ctx.send(req.candidate, "eRequestVoteReply", { sender: ctx.self, term: ctx.vars.currentTerm, voteGranted: false });
    }
  }
}

// Heartbeats and log synchronization from a leader. It edits `ctx.vars.logs` directly,
// with no local alias of it: an alias would make each edit copy the whole log.
function handleAppendEntries(ctx: ServerCtx, resp: AppendEntries) {
  if (resp.term < ctx.vars.currentTerm) {
    // a heartbeat from a leader with an outdated term
    ctx.send(resp.leader, "eAppendEntriesReply", {
      sender: ctx.self,
      term: ctx.vars.currentTerm,
      success: false,
      matchedIndex: -1,
    });
  } else if (ctx.vars.logs.length <= resp.prevLogIndex) {
    // the log is very outdated: re-sync from the end of my log
    ctx.update({ leader: resp.leader });
    ctx.send(resp.leader, "eAppendEntriesReply", {
      sender: ctx.self,
      term: ctx.vars.currentTerm,
      success: false,
      matchedIndex: ctx.vars.logs.length,
    });
  } else if (resp.prevLogIndex >= 0 && ctx.vars.logs[resp.prevLogIndex].term !== resp.prevLogTerm) {
    // consistency check failed: report the first index of the mismatched term
    ctx.update({ leader: resp.leader });
    let ptr = resp.prevLogIndex;
    const mismatchedTerm = ctx.vars.logs[ptr].term;
    while (ptr > 0 && ctx.vars.logs[ptr].term === mismatchedTerm) {
      ptr = ptr - 1;
    }
    ctx.send(resp.leader, "eAppendEntriesReply", {
      sender: ctx.self,
      term: ctx.vars.currentTerm,
      success: false,
      matchedIndex: ptr,
    });
  } else {
    ctx.update({ leader: resp.leader });
    // find the first entry that disagrees
    let i = resp.prevLogIndex + 1;
    let j = 0;
    while (i < ctx.vars.logs.length && j < resp.entries.length && ctx.vars.logs[i].term === resp.entries[j].term) {
      i = i + 1;
      j = j + 1;
    }
    // delete it and everything after it
    while (i < ctx.vars.logs.length) {
      ctx.update({ logs: remove(ctx.vars.logs, lastLogIndex(ctx.vars.logs)) });
    }
    // append the leader's entries
    j = 0;
    while (j < resp.entries.length) {
      const k = resp.prevLogIndex + 1 + j;
      if (!ctx.vars.logs.includes(resp.entries[j])) {
        if (k === ctx.vars.logs.length) {
          ctx.update({ logs: append(ctx.vars.logs, resp.entries[j]) });
        } else {
          ctx.update({ logs: insertAt(ctx.vars.logs, k, resp.entries[j]) });
        }
      } else {
        ctx.assert(resp.entries[j] === ctx.vars.logs[k], "Inconsistent log entry");
      }
      j = j + 1;
    }
    if (resp.leaderCommit > ctx.vars.commitIndex) {
      ctx.update({ commitIndex: min(resp.leaderCommit, lastLogIndex(ctx.vars.logs)) });
    }
    executeCommands(ctx);
    ctx.send(resp.leader, "eAppendEntriesReply", {
      sender: ctx.self,
      term: ctx.vars.currentTerm,
      success: true,
      matchedIndex: lastLogIndex(ctx.vars.logs),
    });
  }
}

// The entries of `logs` from index `from` on.
function entriesFrom(logs: Log, from: number): Log {
  let entries: Log = [];
  let i = from;
  while (i < logs.length) {
    entries = append(entries, logs[i]);
    i = i + 1;
  }
  return entries;
}

function broadcastAppendEntries(ctx: ServerCtx) {
  ctx.assert(ctx.self === ctx.vars.leader, "Only leader can broadcast AppendEntries");
  const logs = ctx.vars.logs;
  for (const target of ctx.vars.peers) {
    if (ctx.self !== target) {
      const next = ctx.vars.nextIndex.get(target)!;
      const prevIndex = next - 1;
      let prevTerm = 0;
      if (prevIndex >= 0 && prevIndex < logs.length) {
        prevTerm = logs[prevIndex].term;
      }
      // empty when there is nothing to send: a plain heartbeat
      ctx.send(target, "eAppendEntries", {
        term: ctx.vars.currentTerm,
        leader: ctx.self,
        prevLogIndex: prevIndex,
        prevLogTerm: prevTerm,
        entries: entriesFrom(logs, next),
        leaderCommit: ctx.vars.commitIndex,
      });
    }
  }
}

// Commits the largest index a majority has matched (in the current term), then applies and
// answers the committed entries.
function leaderCommits(ctx: ServerCtx) {
  ctx.assert(ctx.self === ctx.vars.leader, "Only leader can execute the log on its own");
  const logs = ctx.vars.logs;
  let nextCommit = lastLogIndex(logs);
  let found = false;
  while (!found && nextCommit > ctx.vars.commitIndex) {
    // counting itself first
    let validMatchIndices = 1;
    for (const target of ctx.vars.peers) {
      if (target !== ctx.self && ctx.vars.matchIndex.get(target)! >= nextCommit) {
        validMatchIndices = validMatchIndices + 1;
      }
    }
    if (validMatchIndices > Math.trunc(ctx.vars.clusterSize / 2) && logs[nextCommit].term === ctx.vars.currentTerm) {
      ctx.update({ commitIndex: nextCommit });
      found = true;
    } else {
      nextCommit = nextCommit - 1;
    }
  }
  const emptyCache: ReadonlyMap<number, RaftPutResp> = new Map();
  while (ctx.vars.lastApplied < ctx.vars.commitIndex) {
    const idx = ctx.vars.lastApplied + 1;
    const e = logs[idx];
    ctx.update({ lastApplied: idx });
    ctx.announce("eEntryApplied", {
      logIndex: idx,
      term: e.term,
      key: e.key,
      value: e.value,
      transId: e.transId,
      client: e.client,
    });
    ctx.update({ kvStore: executePut(ctx.vars.kvStore, e.key, e.value).newState });
    ctx.announce("ePutResp", { client: e.client, transId: e.transId, key: e.key, value: e.value });
    const resp: RaftPutResp = { sender: ctx.self, client: e.client, transId: e.transId, key: e.key };
    ctx.send(e.client, "eRaftPutResponse", resp);
    ctx.update({
      clientPutRequestCache: put(
        ctx.vars.clientPutRequestCache,
        e.client,
        put(getOr(ctx.vars.clientPutRequestCache, e.client, emptyCache), e.transId, resp),
      ),
    });
  }
}

// Answers a request that was already served from the cache. Returns true when it did.
function checkClientRequestCache(ctx: ServerCtx, client: MachineId, transId: number): boolean {
  const gets = ctx.vars.clientGetRequestCache;
  if (gets.has(client) && gets.get(client)!.has(transId)) {
    ctx.send(client, "eRaftGetResponse", gets.get(client)!.get(transId)!);
    return true;
  }
  const puts = ctx.vars.clientPutRequestCache;
  if (puts.has(client) && puts.get(client)!.has(transId)) {
    ctx.send(client, "eRaftPutResponse", puts.get(client)!.get(transId)!);
    return true;
  }
  return false;
}

// Applies the entries from lastApplied + 1 to commitIndex.
function executeCommands(ctx: ServerCtx) {
  while (ctx.vars.lastApplied < ctx.vars.commitIndex) {
    const idx = ctx.vars.lastApplied + 1;
    const e = ctx.vars.logs[idx];
    ctx.update({ lastApplied: idx });
    ctx.announce("eEntryApplied", {
      logIndex: idx,
      term: e.term,
      key: e.key,
      value: e.value,
      transId: e.transId,
      client: e.client,
    });
    ctx.update({ kvStore: executePut(ctx.vars.kvStore, e.key, e.value).newState });
  }
}

function notifyViewLog(ctx: ServerCtx) {
  ctx.update({ logNotifyTimestamp: ctx.vars.logNotifyTimestamp + 1 });
  ctx.send(ctx.vars.viewServer!, "eNotifyLog", {
    timestamp: ctx.vars.logNotifyTimestamp,
    server: ctx.self,
    log: ctx.vars.logs,
  });
}

function updateTermAndVote(ctx: ServerCtx, term: number) {
  if (term > ctx.vars.currentTerm) {
    // a new term: no vote cast in it yet
    ctx.update({ votedFor: null });
  }
  ctx.update({ currentTerm: term });
}

// A crash: volatile state is lost. The caller then becomes a follower.
function resetVolatile(ctx: ServerCtx) {
  ctx.update({
    commitIndex: -1,
    lastApplied: -1,
    nextIndex: fillMap(ctx.self, ctx.vars.nextIndex, ctx.vars.peers, 0),
    matchIndex: fillMap(ctx.self, ctx.vars.matchIndex, ctx.vars.peers, -1),
  });
}

// A node in the Raft cluster (Ongaro and Ousterhout, 2014), without log compaction or
// reconfiguration.
export const Server = machine(E)<ServerVars, ServerState>({
  vars: {
    serverId: 0,
    kvStore: new Map(),
    leader: null,
    clusterSize: 0,
    peers: new Set(),
    viewServer: null,
    nextIndex: new Map(),
    matchIndex: new Map(),
    currentTerm: 0,
    logs: [],
    votedFor: null,
    votesReceived: new Set(),
    commitIndex: -1,
    lastApplied: -1,
    logNotifyTimestamp: 0,
    requestSeqNum: 0,
    clientPutRequestQueue: [],
    clientGetRequestQueue: [],
    clientPutRequestCache: new Map(),
    clientGetRequestCache: new Map(),
  },
  initial: "Init",
  states: {
    Init: {
      on: {
        eServerInit: (ctx, setup) => {
          ctx.assert(setup.cluster.has(ctx.self), "Server should be in the cluster");
          ctx.update({
            serverId: setup.myId,
            clusterSize: setup.cluster.size,
            peers: setup.cluster,
            viewServer: setup.viewServer,
          });
          ctx.goto("Follower");
        },
      },
      ignore: ["eReset", "eElectionTimeout", "eHeartbeatTimeout"],
    },
    Follower: {
      entry: (ctx) => {
        // no known leader upon becoming a follower
        ctx.update({ leader: null });
        ctx.send(ctx.vars.viewServer!, "eViewChangedFollower", { server: ctx.self });
      },
      on: {
        eShutdown: (ctx) => ctx.goto("FinishedServing"),
        eReset: (ctx) => {
          resetVolatile(ctx);
          ctx.goto("Follower");
        },
        eRequestVote: (ctx, payload) => handleRequestVote(ctx, payload),
        eClientPutRequest: (ctx, payload) => respondOrForwardPut(ctx, payload),
        eClientGetRequest: (ctx, payload) => respondOrForwardGet(ctx, payload),
        eAppendEntries: (ctx, payload) => {
          if (payload.term >= ctx.vars.currentTerm) {
            if (ctx.vars.leader !== null && payload.leader !== ctx.vars.leader) {
              ctx.update({ votedFor: null });
            }
            ctx.update({ leader: payload.leader });
            updateTermAndVote(ctx, payload.term);
          }
          handleAppendEntries(ctx, payload);
          if (ctx.vars.leader !== null) {
            // pass queued client requests on to the leader
            drainRequestQueuesTo(ctx, ctx.vars.leader!);
          }
        },
        eElectionTimeout: (ctx) => ctx.goto("Candidate"),
        eHeartbeatTimeout: (ctx) => notifyViewLog(ctx),
      },
      ignore: ["eRequestVoteReply", "eAppendEntriesReply"],
    },
    Candidate: {
      entry: (ctx) => {
        ctx.send(ctx.vars.viewServer!, "eViewChangedCandidate", { server: ctx.self });
        const none: ReadonlySet<MachineId> = new Set();
        ctx.update({ currentTerm: ctx.vars.currentTerm + 1, votedFor: null, votesReceived: add(none, ctx.self) });
        // a single server needs no votes
        if (ctx.vars.votesReceived.size > Math.trunc(ctx.vars.clusterSize / 2)) {
          ctx.goto("Leader");
        }
        for (const peer of ctx.vars.peers) {
          if (peer !== ctx.self) {
            ctx.send(peer, "eRequestVote", {
              term: ctx.vars.currentTerm,
              candidate: ctx.self,
              lastLogIndex: lastLogIndex(ctx.vars.logs),
              lastLogTerm: lastLogTerm(ctx.vars.logs),
            });
          }
        }
      },
      on: {
        eClientPutRequest: (ctx, payload) => {
          if (!checkClientRequestCache(ctx, payload.client, payload.transId)) {
            queuePut(ctx, payload);
          }
        },
        eShutdown: (ctx) => ctx.goto("FinishedServing"),
        eAppendEntries: (ctx, payload) => {
          if (payload.term >= ctx.vars.currentTerm) {
            // there is a leader: become its follower
            updateTermAndVote(ctx, payload.term);
            handleAppendEntries(ctx, payload);
            ctx.goto("Follower");
          }
          handleAppendEntries(ctx, payload);
        },
        eAppendEntriesReply: (ctx, payload) => {
          if (payload.term > ctx.vars.currentTerm) {
            updateTermAndVote(ctx, payload.term);
            ctx.goto("Follower");
          }
        },
        eRequestVoteReply: (ctx, payload) => {
          if (payload.term > ctx.vars.currentTerm) {
            // a higher term: become a follower
            updateTermAndVote(ctx, payload.term);
            ctx.goto("Follower");
          } else if (payload.voteGranted && payload.term === ctx.vars.currentTerm) {
            ctx.update({ votesReceived: add(ctx.vars.votesReceived, payload.sender) });
            if (ctx.vars.votesReceived.size > Math.trunc(ctx.vars.clusterSize / 2)) {
              // a majority: become the leader
              ctx.goto("Leader");
            }
          }
        },
        eRequestVote: (ctx, payload) => {
          if (payload.term > ctx.vars.currentTerm) {
            updateTermAndVote(ctx, payload.term);
            handleRequestVote(ctx, payload);
            ctx.goto("Follower");
          }
          ctx.send(payload.candidate, "eRequestVoteReply", {
            sender: ctx.self,
            term: ctx.vars.currentTerm,
            voteGranted: false,
          });
        },
        eReset: (ctx) => {
          resetVolatile(ctx);
          ctx.goto("Follower");
        },
        eElectionTimeout: (ctx) => ctx.goto("Candidate"),
        eHeartbeatTimeout: (ctx) => notifyViewLog(ctx),
      },
      ignore: ["eClientGetRequest"],
    },
    Leader: {
      entry: (ctx) => {
        ctx.send(ctx.vars.viewServer!, "eViewChangedLeader", { server: ctx.self });
        ctx.update({
          leader: ctx.self,
          nextIndex: fillMap(ctx.self, ctx.vars.nextIndex, ctx.vars.peers, ctx.vars.logs.length),
          matchIndex: fillMap(ctx.self, ctx.vars.matchIndex, ctx.vars.peers, -1),
        });
        ctx.announce("eBecomeLeader", {
          term: ctx.vars.currentTerm,
          leader: ctx.self,
          log: ctx.vars.logs,
          commitIndex: ctx.vars.commitIndex,
        });
        // first serve the queued client requests itself
        drainRequestQueuesTo(ctx, ctx.self);
        broadcastAppendEntries(ctx);
      },
      on: {
        eShutdown: (ctx) => ctx.goto("FinishedServing"),
        eRequestVote: (ctx, payload) => {
          if (ctx.vars.currentTerm < payload.term) {
            handleRequestVote(ctx, payload);
            updateTermAndVote(ctx, payload.term);
            ctx.goto("Follower");
          }
          ctx.send(payload.candidate, "eRequestVoteReply", {
            sender: ctx.self,
            term: ctx.vars.currentTerm,
            voteGranted: false,
          });
        },
        eRequestVoteReply: (ctx, payload) => {
          if (payload.term > ctx.vars.currentTerm) {
            updateTermAndVote(ctx, payload.term);
            ctx.goto("Follower");
          }
        },
        eHeartbeatTimeout: (ctx) => {
          broadcastAppendEntries(ctx);
          leaderCommits(ctx);
          notifyViewLog(ctx);
        },
        eAppendEntries: (ctx, payload) => {
          if (payload.term > ctx.vars.currentTerm) {
            // another leader with a higher term: handle it, then step down
            updateTermAndVote(ctx, payload.term);
            handleAppendEntries(ctx, payload);
            updateTermAndVote(ctx, payload.term);
            ctx.goto("Follower");
          } else if (payload.term < ctx.vars.currentTerm) {
            ctx.send(payload.leader, "eAppendEntriesReply", {
              sender: ctx.self,
              term: ctx.vars.currentTerm,
              success: false,
              matchedIndex: -1,
            });
            leaderCommits(ctx);
          }
        },
        eAppendEntriesReply: (ctx, payload) => {
          if (payload.term < ctx.vars.currentTerm) {
            return; // outdated
          }
          if (payload.term > ctx.vars.currentTerm) {
            // a reply from a leader with a higher term: step down
            updateTermAndVote(ctx, payload.term);
            ctx.goto("Follower");
          }
          if (payload.success) {
            // replies can be delayed, so keep the larger indices
            ctx.update({
              nextIndex: put(
                ctx.vars.nextIndex,
                payload.sender,
                max(ctx.vars.nextIndex.get(payload.sender)!, payload.matchedIndex + 1),
              ),
              matchIndex: put(
                ctx.vars.matchIndex,
                payload.sender,
                max(ctx.vars.matchIndex.get(payload.sender)!, payload.matchedIndex),
              ),
            });
            leaderCommits(ctx);
          } else if (payload.matchedIndex >= 0) {
            // a log mismatch: re-sync from the (possibly) first mismatched index. A negative
            // index is an outdated rejection of an earlier term, which is safe to ignore.
            ctx.update({
              nextIndex: put(
                ctx.vars.nextIndex,
                payload.sender,
                min(payload.matchedIndex, ctx.vars.nextIndex.get(payload.sender)!),
              ),
            });
          }
        },
        eClientGetRequest: (ctx, payload) => {
          if (checkClientRequestCache(ctx, payload.client, payload.transId)) {
            return;
          }
          ctx.announce("eGetReq", { client: payload.client, transId: payload.transId, key: payload.key });
          const res = executeGet(ctx.vars.kvStore, payload.key).result;
          const resp: RaftGetResp = {
            sender: ctx.self,
            client: payload.client,
            success: res.success,
            transId: payload.transId,
            value: res.value,
          };
          ctx.send(payload.client, "eRaftGetResponse", resp);
          ctx.announce("eGetResp", {
            client: payload.client,
            transId: payload.transId,
            success: res.success,
            key: payload.key,
            value: res.value,
          });
          const empty: ReadonlyMap<number, RaftGetResp> = new Map();
          ctx.update({
            clientGetRequestCache: put(
              ctx.vars.clientGetRequestCache,
              payload.client,
              put(getOr(ctx.vars.clientGetRequestCache, payload.client, empty), payload.transId, resp),
            ),
          });
        },
        eClientPutRequest: (ctx, payload) => {
          if (checkClientRequestCache(ctx, payload.client, payload.transId)) {
            return;
          }
          const newEntry: LogEntry = {
            term: ctx.vars.currentTerm,
            key: payload.key,
            value: payload.value,
            client: payload.client,
            transId: payload.transId,
          };
          if (!ctx.vars.logs.includes(newEntry)) {
            ctx.update({ logs: append(ctx.vars.logs, newEntry) });
            ctx.announce("ePutReq", {
              client: payload.client,
              transId: payload.transId,
              key: payload.key,
              value: payload.value,
            });
          }
          // send each peer what it is missing
          const logs = ctx.vars.logs;
          for (const target of ctx.vars.peers) {
            if (target !== ctx.self && ctx.vars.nextIndex.get(target)! < logs.length) {
              const next = ctx.vars.nextIndex.get(target)!;
              ctx.send(target, "eAppendEntries", {
                term: ctx.vars.currentTerm,
                leader: ctx.self,
                prevLogIndex: next - 1,
                prevLogTerm: getLogTerm(logs, next - 1),
                entries: entriesFrom(logs, next),
                leaderCommit: ctx.vars.commitIndex,
              });
            }
          }
          leaderCommits(ctx);
        },
        eReset: (ctx) => {
          resetVolatile(ctx);
          ctx.goto("Follower");
        },
      },
      ignore: ["eElectionTimeout"],
    },
    FinishedServing: {
      ignore: [
        "eShutdown",
        "eRequestVote",
        "eRequestVoteReply",
        "eAppendEntries",
        "eAppendEntriesReply",
        "eClientPutRequest",
        "eClientGetRequest",
        "eHeartbeatTimeout",
        "eElectionTimeout",
      ],
    },
  },
});

// ---- View service (View.p) ----------------------------------------------------------------

type ViewVars = {
  numServers: number;
  numClients: number;
  // the chance in [0, 100) that a follower misses heartbeats (an election timeout)
  timeoutRate: number;
  // the chance in [0, 100) that a leader or candidate crashes
  crashRate: number;
  // how many failures may still be injected
  numFailures: number;
  servers: ReadonlySet<MachineId>;
  triggerTimer: MachineId | null;
  clientsDone: ReadonlySet<MachineId>;
  followers: ReadonlySet<MachineId>;
  leaders: ReadonlySet<MachineId>;
  candidates: ReadonlySet<MachineId>;
  // servers not yet sent an election timeout while there was no leader
  requestVotePendingSet: ReadonlySet<MachineId>;
  serverLogs: ReadonlyMap<MachineId, Log>;
  lastSeenLogs: ReadonlyMap<MachineId, number>;
  // heartbeat rounds without a leader
  noLeaderRounds: number;
};
type ViewState = "Init" | "Monitoring" | "ViewServiceEnd";
type ViewCtx = MachineCtx<Ev, ViewVars, ViewState>;

// A nondeterministic workload of `numCmd` commands.
function randomWorkload(ctx: AnyCtx, numCmd: number): ReadonlyArray<Command> {
  ctx.assert(numCmd <= 100, "Too many commands!");
  let cmds: ReadonlyArray<Command> = [];
  let puts: ReadonlySet<number> = new Set();
  let i = 0;
  while (i < numCmd) {
    // an existing key or a new one
    let key = 0;
    if (puts.size > 0 && ctx.chooseBool()) {
      key = ctx.choose(puts);
    } else {
      key = ctx.choose(10);
      puts = add(puts, key);
    }
    if (puts.size === 0 || ctx.chooseBool()) {
      cmds = append(cmds, { op: "PUT", key, value: ctx.choose(1024) });
    } else {
      cmds = append(cmds, { op: "GET", key, value: -1 });
    }
    i = i + 1;
  }
  return cmds;
}

// The server with the most up-to-date log, as far as the view knows. Upstream takes a set
// of choices but looks at every server.
function mostUpToDateServer(ctx: ViewCtx): MachineId {
  let candidate: MachineId | null = null;
  let term = 0;
  let length = 0;
  for (const server of ctx.vars.servers) {
    const log = ctx.vars.serverLogs.get(server)!;
    if (candidate === null) {
      candidate = server;
      term = lastLogTerm(log);
      length = log.length;
    } else if (log.length > 0) {
      if (term < lastLogTerm(log)) {
        term = lastLogTerm(log);
        length = log.length;
        candidate = server;
      } else if (term === lastLogTerm(log) && length < log.length) {
        length = log.length;
        candidate = server;
      }
    }
  }
  return candidate!;
}

// Tracks the roles of the servers, injects failures and shuts the cluster down.
export const View = machine(E)<ViewVars, ViewState>({
  vars: {
    numServers: 0,
    numClients: 0,
    timeoutRate: 0,
    crashRate: 0,
    numFailures: 0,
    servers: new Set(),
    triggerTimer: null,
    clientsDone: new Set(),
    followers: new Set(),
    leaders: new Set(),
    candidates: new Set(),
    requestVotePendingSet: new Set(),
    serverLogs: new Map(),
    lastSeenLogs: new Map(),
    noLeaderRounds: 0,
  },
  initial: "Init",
  states: {
    Init: {
      entry: (ctx) => {
        let i = 0;
        while (i < ctx.vars.numServers) {
          const server = ctx.new(Server);
          ctx.update({ servers: add(ctx.vars.servers, server), serverLogs: put(ctx.vars.serverLogs, server, []) });
          i = i + 1;
        }
        i = 0;
        for (const server of ctx.vars.servers) {
          ctx.send(server, "eServerInit", { myId: i, cluster: ctx.vars.servers, viewServer: ctx.self });
          ctx.update({ followers: add(ctx.vars.followers, server) });
          i = i + 1;
        }
        ctx.update({ triggerTimer: ctx.new(Timer, { holder: ctx.self }) });
        i = 0;
        while (i < ctx.vars.numClients) {
          ctx.new(Client, { view: ctx.self, servers: ctx.vars.servers, worklist: randomWorkload(ctx, 3) });
          i = i + 1;
        }
        ctx.goto("Monitoring");
      },
    },
    Monitoring: {
      entry: (ctx) => {
        ctx.send(ctx.vars.triggerTimer!, "eStartTimer");
        const server = ctx.choose(ctx.vars.servers);
        ctx.update({ candidates: add(ctx.vars.candidates, server) });
        ctx.send(server, "eElectionTimeout");
      },
      on: {
        eNotifyLog: (ctx, payload) => {
          // keep only the newest log of each server
          if (
            !ctx.vars.lastSeenLogs.has(payload.server) ||
            ctx.vars.lastSeenLogs.get(payload.server)! < payload.timestamp
          ) {
            ctx.update({
              lastSeenLogs: put(ctx.vars.lastSeenLogs, payload.server, payload.timestamp),
              serverLogs: put(ctx.vars.serverLogs, payload.server, payload.log),
            });
          }
        },
        eViewChangedLeader: (ctx, { server }) => {
          ctx.update({
            noLeaderRounds: 0,
            leaders: add(ctx.vars.leaders, server),
            followers: remove(ctx.vars.followers, server),
            candidates: remove(ctx.vars.candidates, server),
          });
        },
        eViewChangedFollower: (ctx, { server }) => {
          ctx.update({
            followers: add(ctx.vars.followers, server),
            candidates: remove(ctx.vars.candidates, server),
            leaders: remove(ctx.vars.leaders, server),
          });
        },
        eViewChangedCandidate: (ctx, { server }) => {
          ctx.update({
            candidates: add(ctx.vars.candidates, server),
            followers: remove(ctx.vars.followers, server),
            leaders: remove(ctx.vars.leaders, server),
          });
        },
        eHeartbeatTimeout: (ctx) => {
          if (ctx.vars.leaders.size === 0) {
            if (ctx.vars.noLeaderRounds % 25 === 0 && ctx.vars.requestVotePendingSet.size > 0) {
              // start an election on the most up-to-date server or a random one
              const server = ctx.chooseBool()
                ? mostUpToDateServer(ctx)
                : ctx.choose(ctx.vars.requestVotePendingSet);
              ctx.update({ requestVotePendingSet: remove(ctx.vars.requestVotePendingSet, server) });
              ctx.send(server, "eElectionTimeout");
              ctx.update({
                candidates: add(ctx.vars.candidates, server),
                followers: remove(ctx.vars.followers, server),
                noLeaderRounds: 0,
              });
            }
            if (ctx.vars.requestVotePendingSet.size === 0) {
              ctx.update({ requestVotePendingSet: ctx.vars.servers });
            }
            ctx.update({ noLeaderRounds: ctx.vars.noLeaderRounds + 1 });
          } else {
            for (const server of ctx.vars.servers) {
              ctx.send(server, "eHeartbeatTimeout");
            }
            for (const server of ctx.vars.followers) {
              if (ctx.choose(100) < ctx.vars.timeoutRate && ctx.vars.numFailures > 0) {
                // failure injection: a follower times out
                ctx.send(server, "eElectionTimeout");
                ctx.update({ numFailures: ctx.vars.numFailures - 1 });
                ctx.send(ctx.vars.triggerTimer!, "eStartTimer");
                return;
              }
            }
            for (const server of ctx.vars.leaders) {
              if (ctx.choose(100) < ctx.vars.crashRate && ctx.vars.numFailures > 0) {
                // failure injection: a leader crashes
                ctx.send(server, "eReset");
                ctx.update({ numFailures: ctx.vars.numFailures - 1 });
                ctx.send(ctx.vars.triggerTimer!, "eStartTimer");
                return;
              }
            }
            for (const server of ctx.vars.candidates) {
              if (ctx.choose(100) < ctx.vars.crashRate && ctx.vars.numFailures > 0) {
                // failure injection: a candidate crashes
                ctx.send(server, "eReset");
                ctx.update({ numFailures: ctx.vars.numFailures - 1 });
                ctx.send(ctx.vars.triggerTimer!, "eStartTimer");
                return;
              }
            }
          }
          ctx.send(ctx.vars.triggerTimer!, "eStartTimer");
        },
        eClientFinished: (ctx, { client }) => {
          ctx.update({ clientsDone: add(ctx.vars.clientsDone, client) });
          if (ctx.vars.clientsDone.size === ctx.vars.numClients) {
            for (const server of ctx.vars.servers) {
              ctx.send(server, "eShutdown");
            }
            ctx.goto("ViewServiceEnd");
          }
        },
      },
    },
    ViewServiceEnd: {
      entry: (ctx) => {
        ctx.send(ctx.vars.triggerTimer!, "eShutdown");
      },
      ignore: [
        "eClientFinished",
        "eHeartbeatTimeout",
        "eViewChangedCandidate",
        "eNotifyLog",
        "eViewChangedLeader",
        "eViewChangedFollower",
      ],
    },
  },
});

// ---- Specs (PSpec) ------------------------------------------------------------------------

// Liveness: every client that sends a request eventually finishes.
export const LivenessClientsDone = spec(E)({
  observes: ["eClientPutRequest", "eClientGetRequest", "eClientFinishedMonitor"],
  vars: {
    activeClients: new Set<MachineId>() as ReadonlySet<MachineId>,
    finishedClients: new Set<MachineId>() as ReadonlySet<MachineId>,
  },
  initial: "AllClientsDone",
  states: {
    ClientsActive: {
      hot: true,
      on: {
        eClientFinishedMonitor: (ctx, { client }) => {
          ctx.update({ finishedClients: add(ctx.vars.finishedClients, client) });
          if (ctx.vars.finishedClients === ctx.vars.activeClients) {
            ctx.goto("AllClientsDone");
          }
        },
        eClientPutRequest: (ctx, payload) => {
          if (payload.client === payload.sender) {
            ctx.update({ activeClients: add(ctx.vars.activeClients, payload.client) });
          }
        },
        eClientGetRequest: (ctx, payload) => {
          if (payload.client === payload.sender) {
            ctx.update({ activeClients: add(ctx.vars.activeClients, payload.client) });
          }
        },
      },
    },
    AllClientsDone: {
      cold: true,
      on: {
        eClientPutRequest: (ctx, payload) => {
          if (payload.client === payload.sender) {
            ctx.update({ activeClients: add(ctx.vars.activeClients, payload.client) });
            ctx.goto("ClientsActive");
          }
        },
        eClientGetRequest: (ctx, payload) => {
          if (payload.client === payload.sender) {
            ctx.update({ activeClients: add(ctx.vars.activeClients, payload.client) });
            ctx.goto("ClientsActive");
          }
        },
        eClientFinishedMonitor: (ctx) => {
          ctx.assert(false, "Received a client finished event after all clients are done.");
        },
      },
    },
  },
});

// Liveness: every request a client waits on is eventually answered.
export const LivenessProgress = spec(E)({
  observes: ["eClientWaitingResponse", "eClientGotResponse"],
  vars: { clientRequests: new Set<RequestMeta>() as ReadonlySet<RequestMeta> },
  initial: "Done",
  states: {
    PendingRequestsExist: {
      hot: true,
      on: {
        eClientWaitingResponse: (ctx, req) => {
          ctx.update({ clientRequests: add(ctx.vars.clientRequests, req) });
        },
        eClientGotResponse: (ctx, req) => {
          ctx.update({ clientRequests: remove(ctx.vars.clientRequests, req) });
          if (ctx.vars.clientRequests.size === 0) {
            ctx.goto("Done");
          }
        },
      },
    },
    Done: {
      cold: true,
      on: {
        eClientWaitingResponse: (ctx, req) => {
          ctx.update({ clientRequests: add(ctx.vars.clientRequests, req) });
          ctx.goto("PendingRequestsExist");
        },
      },
    },
  },
});

// Every entry committed before a leader is elected is in that leader's log.
export const SafetyLeaderCompleteness = spec(E)({
  observes: ["eBecomeLeader"],
  vars: { committedLogs: new Set<LogEntry>() as ReadonlySet<LogEntry> },
  initial: "MonitoringLeaderChange",
  states: {
    MonitoringLeaderChange: {
      on: {
        eBecomeLeader: (ctx, payload) => {
          for (const e of ctx.vars.committedLogs) {
            ctx.assert(
              payload.log.includes(e),
              `${e.term}:${e.key}=${e.value} was committed before but not in the new leader's log`,
            );
          }
          let i = 0;
          while (i <= payload.commitIndex) {
            ctx.update({ committedLogs: add(ctx.vars.committedLogs, payload.log[i]) });
            i = i + 1;
          }
        },
      },
    },
  },
});

// Do two logs agree on everything up to their last common entry?
function checkLogMatching(xs: Log, ys: Log): boolean {
  let logsA = xs;
  let logsB = ys;
  if (xs.length > ys.length) {
    logsA = ys;
    logsB = xs;
  }
  let i = logsA.length - 1;
  while (i >= 0 && logsA[i] !== logsB[i]) {
    i = i - 1;
  }
  while (i >= 0) {
    if (logsA[i] !== logsB[i]) {
      return false;
    }
    i = i - 1;
  }
  return true;
}

// Logs that share an entry agree on all entries before it. Upstream records only the first
// log each server reports.
export const SafetyLogMatching = spec(E)({
  observes: ["eNotifyLog"],
  vars: { allLogs: new Map<MachineId, Log>() as ReadonlyMap<MachineId, Log> },
  initial: "MonitorLogUpdates",
  states: {
    MonitorLogUpdates: {
      on: {
        eNotifyLog: (ctx, payload) => {
          if (!ctx.vars.allLogs.has(payload.server)) {
            ctx.update({ allLogs: put(ctx.vars.allLogs, payload.server, payload.log) });
          }
          // each unordered pair once, as upstream's i < j loop
          let i = 0;
          for (const s1 of ctx.vars.allLogs.keys()) {
            let j = 0;
            for (const s2 of ctx.vars.allLogs.keys()) {
              if (j > i) {
                ctx.assert(checkLogMatching(ctx.vars.allLogs.get(s1)!, ctx.vars.allLogs.get(s2)!));
              }
              j = j + 1;
            }
            i = i + 1;
          }
        },
      },
    },
  },
});

// At most one leader per term.
export const SafetyOneLeader = spec(E)({
  observes: ["eBecomeLeader"],
  vars: { termToLeader: new Map<number, MachineId>() as ReadonlyMap<number, MachineId> },
  initial: "Init",
  states: {
    Init: {
      on: {
        eBecomeLeader: (ctx, payload) => {
          if (ctx.vars.termToLeader.has(payload.term)) {
            ctx.assert(
              ctx.vars.termToLeader.get(payload.term)! === payload.leader,
              `At term ${payload.term} there are multiple leaders`,
            );
          }
          ctx.update({ termToLeader: put(ctx.vars.termToLeader, payload.term, payload.leader) });
        },
      },
    },
  },
});

// Every server applies the same entry at each log index.
export const SafetyStateMachine = spec(E)({
  observes: ["eEntryApplied"],
  vars: { appliedEntries: new Map<number, LogEntry>() as ReadonlyMap<number, LogEntry> },
  initial: "MonitorEntryApplied",
  states: {
    MonitorEntryApplied: {
      on: {
        eEntryApplied: (ctx, payload) => {
          const entry: LogEntry = {
            term: payload.term,
            key: payload.key,
            value: payload.value,
            client: payload.client,
            transId: payload.transId,
          };
          if (!ctx.vars.appliedEntries.has(payload.logIndex)) {
            ctx.update({ appliedEntries: put(ctx.vars.appliedEntries, payload.logIndex, entry) });
          }
          ctx.assert(
            ctx.vars.appliedEntries.get(payload.logIndex)! === entry,
            `Entry@${payload.logIndex} applied before does not match`,
          );
        },
      },
    },
  },
});

type SyncVars = {
  localKVStore: KVStore;
  getRequestMap: ReadonlyMap<MachineId, ReadonlyMap<number, number>>;
  putRequestMap: ReadonlyMap<MachineId, ReadonlyMap<number, { key: number; value: number }>>;
  seenId: ReadonlyMap<MachineId, ReadonlySet<number>>;
  respondedId: ReadonlyMap<MachineId, ReadonlySet<number>>;
  currentLeader: MachineId | null;
  term: number;
};
type SyncCtx = SpecMachineCtx<Ev, SyncVars, "Listening">;

function checkResponseValid(ctx: SyncCtx, client: MachineId, sender: MachineId, transId: number) {
  ctx.assert(ctx.vars.currentLeader !== null, "Leader is un-initialized but got an eRaftResponse!");
  if (ctx.vars.currentLeader === sender) {
    ctx.assert(ctx.vars.seenId.has(client), "Responding to a client that has not sent any request");
    ctx.assert(ctx.vars.seenId.get(client)!.has(transId), `Responding to a non-existing transactionId ${transId}`);
  }
}

// Sets up the per-client entries of the request maps, and records a client's own requests.
function seeRequest(ctx: SyncCtx, client: MachineId, sender: MachineId, transId: number) {
  const noIds: ReadonlySet<number> = new Set();
  if (!ctx.vars.seenId.has(client)) {
    ctx.update({ seenId: put(ctx.vars.seenId, client, noIds) });
  }
  if (!ctx.vars.respondedId.has(client)) {
    ctx.update({ respondedId: put(ctx.vars.respondedId, client, noIds) });
  }
  if (client === sender && !ctx.vars.seenId.get(client)!.has(transId)) {
    ctx.update({ seenId: put(ctx.vars.seenId, client, add(ctx.vars.seenId.get(client)!, transId)) });
  }
}

// Responses from the current leader are for requests that were made, and match a
// sequential key-value store.
export const SafetySynchronization = spec(E)<SyncVars, "Listening">({
  observes: ["eClientPutRequest", "eClientGetRequest", "eRaftGetResponse", "eRaftPutResponse", "eBecomeLeader"],
  vars: {
    localKVStore: new Map(),
    getRequestMap: new Map(),
    putRequestMap: new Map(),
    seenId: new Map(),
    respondedId: new Map(),
    currentLeader: null,
    term: -1,
  },
  initial: "Listening",
  states: {
    Listening: {
      on: {
        eBecomeLeader: (ctx, payload) => {
          if (payload.term > ctx.vars.term) {
            ctx.update({ currentLeader: payload.leader, term: payload.term });
          }
        },
        eClientGetRequest: (ctx, payload) => {
          seeRequest(ctx, payload.client, payload.sender, payload.transId);
          const none: ReadonlyMap<number, number> = new Map();
          ctx.update({
            getRequestMap: put(
              ctx.vars.getRequestMap,
              payload.client,
              put(getOr(ctx.vars.getRequestMap, payload.client, none), payload.transId, payload.key),
            ),
          });
        },
        eClientPutRequest: (ctx, payload) => {
          seeRequest(ctx, payload.client, payload.sender, payload.transId);
          const none: ReadonlyMap<number, { key: number; value: number }> = new Map();
          ctx.update({
            putRequestMap: put(
              ctx.vars.putRequestMap,
              payload.client,
              put(getOr(ctx.vars.putRequestMap, payload.client, none), payload.transId, {
                key: payload.key,
                value: payload.value,
              }),
            ),
          });
        },
        eRaftGetResponse: (ctx, payload) => {
          checkResponseValid(ctx, payload.client, payload.sender, payload.transId);
          // As upstream: every client is in respondedId by now, so this never runs.
          if (!ctx.vars.respondedId.has(payload.client) && ctx.vars.currentLeader === payload.sender) {
            ctx.update({
              respondedId: put(
                ctx.vars.respondedId,
                payload.client,
                add(ctx.vars.respondedId.get(payload.client)!, payload.transId),
              ),
            });
            const key = ctx.vars.getRequestMap.get(payload.client)!.get(payload.transId)!;
            const res = executeGet(ctx.vars.localKVStore, key).result;
            ctx.assert(res.success === payload.success, `Inconsistent status: ${key}`);
            ctx.assert(
              res.value === payload.value,
              `Inconsistent Get result! Expected ${res.value}, got ${payload.value}`,
            );
          }
        },
        eRaftPutResponse: (ctx, payload) => {
          checkResponseValid(ctx, payload.client, payload.sender, payload.transId);
          if (!ctx.vars.respondedId.has(payload.client) && ctx.vars.currentLeader === payload.sender) {
            ctx.update({
              respondedId: put(
                ctx.vars.respondedId,
                payload.client,
                add(ctx.vars.respondedId.get(payload.client)!, payload.transId),
              ),
            });
            ctx.assert(ctx.vars.putRequestMap.has(payload.client));
            const req = ctx.vars.putRequestMap.get(payload.client)!.get(payload.transId)!;
            ctx.update({ localKVStore: executePut(ctx.vars.localKVStore, req.key, req.value).newState });
          }
        },
      },
    },
  },
});

// ---- Tests (RaftTests.p) ------------------------------------------------------------------

function setUpCluster(
  ctx: AnyCtx,
  numServers: number,
  numClients: number,
  timeoutRate: number,
  crashRate: number,
  numFailures: number,
) {
  ctx.announce("eRaftConfig", { quorumSize: Math.trunc(numServers / 2) + 1 });
  ctx.new(View, { numServers, numClients, timeoutRate, crashRate, numFailures });
}

export const OneClientOneServerReliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 1, 1, 0, 0, 0) } },
});

export const OneClientThreeServersReliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 3, 1, 0, 0, 0) } },
});

export const OneClientThreeServersUnreliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 3, 1, 5, 5, 100) } },
});

export const OneClientFiveServersReliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 5, 1, 0, 0, 0) } },
});

export const OneClientFiveServersUnreliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 5, 1, 5, 5, 100) } },
});

export const TwoClientsThreeServersReliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 3, 2, 0, 0, 0) } },
});

export const TwoClientsThreeServersUnreliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 3, 2, 5, 5, 100) } },
});

export const ThreeClientsOneServerReliable = machine(E)({
  initial: "Init",
  states: { Init: { entry: (ctx) => setUpCluster(ctx, 1, 3, 0, 0, 0) } },
});

export const oneClientOneServerReliable = test({
  main: OneClientOneServerReliable,
  machines: [OneClientOneServerReliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const oneClientThreeServersReliable = test({
  main: OneClientThreeServersReliable,
  machines: [OneClientThreeServersReliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const oneClientThreeServersUnreliable = test({
  main: OneClientThreeServersUnreliable,
  machines: [OneClientThreeServersUnreliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const oneClientFiveServersReliable = test({
  main: OneClientFiveServersReliable,
  machines: [OneClientFiveServersReliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const oneClientFiveServersUnreliable = test({
  main: OneClientFiveServersUnreliable,
  machines: [OneClientFiveServersUnreliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const threeClientsOneServerReliable = test({
  main: ThreeClientsOneServerReliable,
  machines: [ThreeClientsOneServerReliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const twoClientsThreeServersReliable = test({
  main: TwoClientsThreeServersReliable,
  machines: [TwoClientsThreeServersReliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});

export const twoClientsThreeServersUnreliable = test({
  main: TwoClientsThreeServersUnreliable,
  machines: [TwoClientsThreeServersUnreliable, Server, Timer, Client, View],
  assert: [
    SafetyOneLeader,
    SafetyLeaderCompleteness,
    SafetyStateMachine,
    SafetyLogMatching,
    LivenessClientsDone,
    LivenessProgress,
    SafetySynchronization,
  ],
});
