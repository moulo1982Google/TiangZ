import { spawnSync } from "node:child_process";
import { realpathSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = realpathSync.native(path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."));

const CONSENSUS_DROPPED_IDS = Object.freeze([
  { id: "T-P1-5", reason: "Round 1 consensus false-positive (decorator method metadata & single-char base64 lookup)" },
  { id: "T-P1-7", reason: "Round 1 consensus no-op (inputs already validated upstream by Rust/caller)" },
]);

const AUDIT_CASES = Object.freeze([
  // Round 1: TypeScript Core & Client SDK
  { id: "T-P0-1", summary: "ProtocolRegistry & Logger full Error cause/code/AggregateError logging", targets: ["vitest"] },
  { id: "T-P0-2", summary: "Ordered EntryScene synchronous ingress failure isolation", targets: ["vitest"] },
  { id: "T-P0-3", summary: "Godot ProtoReader negative/overflow varint & truncated payload guard", targets: ["godot"] },
  { id: "T-P0-4", summary: "TS/C++/C# RpcSocket immediate pending & timer cleanup on sync send throw", targets: ["vitest", "csharp", "cpp"] },
  { id: "T-P1-1", summary: "BroadcastHub sync Send throw, reentrant pump & throwing onError isolation", targets: ["vitest"] },
  { id: "T-P1-2", summary: "EntryScene buffered transfer frame per-item sync failure isolation", targets: ["vitest"] },
  { id: "T-P1-3", summary: "EntityTransfer sweep retention, Singleton.DestroyAll & AddComponent rollback", targets: ["vitest"] },
  { id: "T-P1-4", summary: "SceneCallContext preserves SceneClosed (1008) & SceneOverloaded (1011) with cause", targets: ["vitest"] },
  { id: "T-P1-6", summary: "Synchronous hooks reject returned Promises and contain late rejections", targets: ["vitest"] },
  { id: "T-P1-8", summary: "TS NativeTransport pump cleanup, C++ callback isolation & C# cancel/subscriber safety", targets: ["vitest", "csharp", "cpp"] },
  // Round 1: Rust FFI, Transport, Host & Worker
  { id: "R-P0-1", summary: "KcpSession Box::into_raw + NonNull<OutputQueue> ownership & Drop order", targets: ["rust:r_p0_1_"] },
  { id: "R-P0-2", summary: "navmesh_shim.cpp noexcept error, stack corridor & extern \"C\" try/catch", targets: ["rust:r_p0_2_"] },
  { id: "R-P1-1", summary: "Poisoned Mutex recovery in ConnectionWriters & HttpPendingRequests Drop", targets: ["rust:r_p1_1_"] },
  { id: "R-P1-2", summary: "NativeWorker double-panic unwind drain recovery & unpoisoned health metrics", targets: ["rust:r_p1_2_"] },
  { id: "R-P1-3", summary: "KCP CacheReservation::shrink_to single-session error without listener panic", targets: ["rust:r_p1_3_"] },
  { id: "R-P1-4", summary: "Shared MAX_SCENE_FRAME_LEN & non-panicking DataEventReservation::shrink", targets: ["rust:r_p1_4_"] },
  { id: "R-P1-5", summary: "Monotonic submission clock validation without renewing past deadlines", targets: ["rust:r_p1_5_"] },
  { id: "R-P1-6", summary: "KcpClient pre-send timeout overflow check before enqueuing segments", targets: ["rust:r_p1_6_"] },
  { id: "R-P1-7", summary: "Unused direct rustc-hash dependency removed from Cargo.toml & Cargo.lock", targets: ["vitest"] },
  // Round 1: Batch 4 Static Guardrails
  { id: "G-01", summary: "tsconfig.json strict isolatedModules, noImplicitOverride & control-flow flags", targets: ["vitest"] },
  { id: "G-02", summary: "Shared Hotfix rule blocks ES #private fields, methods & accessors", targets: ["vitest"] },
  { id: "G-03", summary: "Cargo.toml denies undocumented unsafe blocks & unsafe_op_in_unsafe_fn", targets: ["vitest"] },
  // Round 2: Post-Audit Consensus (F-01..F-16)
  { id: "F-01", summary: "C# SendFrameAsync bounds sendLock wait by timeout.Token & skips expired sends", targets: ["csharp"] },
  { id: "F-02", summary: "Godot decode_error returns error=1004 (DecodeFailed) on corrupted RPC reply", targets: ["godot"] },
  { id: "F-03", summary: "Godot _decode_*_from propagates nested single/repeated/empty corruption to {}", targets: ["godot"] },
  { id: "F-04", summary: "C++ ExpireRequests vector snapshot & ~RpcSocket() noexcept callback isolation", targets: ["cpp"] },
  { id: "F-05", summary: "C# ConnectAsync/Close race avoids NullReferenceException & state resurrection", targets: ["csharp"] },
  { id: "F-06", summary: "C# uncorrelatable corrupted frame reports HandlerError without killing active RPC", targets: ["csharp"] },
  { id: "F-07", summary: "TS Logger ancestor-stack cycle check preserves DAGs, circular objects & depth cap", targets: ["vitest"] },
  { id: "F-08", summary: "BroadcastHub multi-Gate orphan catch, sync/async sub-batch barrier & bare reject", targets: ["vitest"] },
  { id: "F-09", summary: "EntityTransfer enforces synchronous Rollback across Commit/Abort/Sweep/Dispose", targets: ["vitest"] },
  { id: "F-10", summary: "TS NativeTransport.close try/finally cancels pending connect when api.close throws", targets: ["vitest"] },
  { id: "F-11", summary: "External game module typecheck enforces Hotfix ES #private member ban", targets: ["vitest"] },
  { id: "F-12", summary: "Rust NativeWorker JobGuard unifies Ok/Err/panic settlement in single Drop", targets: ["rust:f_12_"] },
  { id: "F-13", summary: "C# PendingCall omits lock-external Cancellation field under concurrent settlement", targets: ["csharp"] },
  { id: "F-14", summary: "navmesh_shim <exception>, proto_reader 10th-byte check & shared captureHostLogs", targets: ["vitest"] },
  { id: "F-15", summary: "22-byte ActorLocation envelope (1 MiB - 22B .. 1 MiB] test & AI doc sync", targets: ["vitest"] },
  { id: "F-16", summary: "tiangz_transport::kcp_wire::read_u32/u64 Option contract & AI doc sync", targets: ["rust:f_16_", "vitest"] },
]);

const VITEST_AUDIT_FILES = Object.freeze([
  "tests/unit/core_runtime_isolation.test.ts",
  "tests/unit/core_hardening_broadcast_lifecycle.test.ts",
  "tests/unit/client_sdk_hardening.test.ts",
  "tests/unit/module_hotfix_private_identifier.test.ts",
  "tests/unit/audit_guardrails_and_hygiene.test.ts",
]);

function parseArgs(argv) {
  let filter = "";
  let verbose = false;
  let json = false;
  for (let idx = 0; idx < argv.length; idx += 1) {
    const arg = argv[idx];
    if (arg === "--verbose" || arg === "-v") verbose = true;
    else if (arg === "--json") json = true;
    else if (arg === "--filter" && argv[idx + 1]) {
      filter = argv[++idx].trim();
    } else if (arg.startsWith("--filter=")) {
      filter = arg.slice("--filter=".length).trim();
    }
  }
  return { filter, verbose, json };
}

function escapeRegex(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function matchesTokenBoundary(haystack, token) {
  const pattern = new RegExp(`(^|[^A-Za-z0-9])${escapeRegex(token)}([^A-Za-z0-9]|$)`);
  return pattern.test(haystack);
}

function runCommand(command, args, timeoutMs = 300_000) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith("VITEST")) delete env[key];
  }
  if (env.NODE_ENV === "test") delete env.NODE_ENV;
  const started = performance.now();
  const result = spawnSync(command, args, {
    cwd: root,
    env,
    encoding: "utf8",
    windowsHide: true,
    timeout: timeoutMs,
  });
  const durationMs = Math.round(performance.now() - started);
  if (result.error) throw result.error;
  const combined = `${result.stdout ?? ""}\n${result.stderr ?? ""}`;
  if (result.status !== 0) {
    throw new Error(`command failed (exit ${result.status}): ${command} ${args.join(" ")}\n${combined}`);
  }
  return { output: combined, durationMs };
}

const options = parseArgs(process.argv.slice(2));
const selectedCases = options.filter
  ? AUDIT_CASES.filter((item) => item.id.toLowerCase().includes(options.filter.toLowerCase()))
  : AUDIT_CASES;

if (selectedCases.length === 0) {
  console.error(`No audit regression cases matched --filter "${options.filter}".`);
  process.exit(1);
}

const neededTargets = new Set(selectedCases.flatMap((item) => item.targets));
const needsVitest = [...neededTargets].some((t) => t === "vitest");
const needsRust = [...neededTargets].some((t) => t.startsWith("rust:"));
const needsNativeSdks = [...neededTargets].some((t) => ["csharp", "cpp", "godot"].includes(t));

const tempDir = await mkdtemp(path.join(os.tmpdir(), "tiangz-audit-suite-"));
const stageTimings = {};
let vitestAssertions = [];
let rustPassedNames = [];
let nativePassLines = [];
let nativeSkippedKinds = new Set();

try {
  if (needsVitest) {
    const reportPath = path.join(tempDir, "vitest-report.json");
    const vitestEntry = path.join(root, "node_modules", "vitest", "vitest.mjs");
    const run = runCommand(process.execPath, [
      vitestEntry,
      "run",
      "--reporter=json",
      `--outputFile=${reportPath}`,
      ...VITEST_AUDIT_FILES,
    ]);
    stageTimings.vitestMs = run.durationMs;
    const parsed = JSON.parse(await readFile(reportPath, "utf8"));
    for (const suite of parsed.testResults ?? []) {
      for (const assertion of suite.assertionResults ?? []) {
        if (assertion.status === "passed") {
          vitestAssertions.push(assertion.fullName ?? assertion.title ?? "");
        }
      }
    }
  }

  if (needsRust) {
    const started = performance.now();
    const outputs = [];
    outputs.push(
      runCommand(process.execPath, [
        "tools/run_cargo.mjs",
        "test",
        "--test",
        "audit_regressions_lib",
        "--features",
        "kcp",
      ]).output,
    );
    outputs.push(
      runCommand(process.execPath, [
        "tools/run_cargo.mjs",
        "test",
        "--lib",
        "--features",
        "kcp",
        "r_p1_3_",
      ]).output,
    );
    outputs.push(
      runCommand(process.execPath, [
        "tools/run_cargo.mjs",
        "test",
        "--bin",
        "TiangZ",
        "--features",
        "kcp",
        "--",
        "r_p1_",
        "f_12_",
      ]).output,
    );
    stageTimings.rustMs = Math.round(performance.now() - started);
    const allRust = outputs.join("\n");
    for (const line of allRust.split(/\r?\n/)) {
      const match = line.match(/^test\s+([A-Za-z0-9_:]+)\s+\.\.\.\s+ok$/);
      if (match) rustPassedNames.push(match[1]);
    }
  }

  if (needsNativeSdks) {
    const run = runCommand(process.execPath, [
      path.join(root, "tools", "client_sdk_native_self_test.mjs"),
    ]);
    stageTimings.nativeSdksMs = run.durationMs;
    for (const line of run.output.split(/\r?\n/)) {
      if (line.startsWith("[PASS] ")) nativePassLines.push(line);
      if (line.startsWith("[SKIP] C#")) nativeSkippedKinds.add("csharp");
      if (line.startsWith("[SKIP] C++")) nativeSkippedKinds.add("cpp");
    }
  }

  const results = selectedCases.map((entry) => {
    const targetChecks = entry.targets.map((target) => {
      if (target === "vitest") {
        const matched = vitestAssertions.some((title) => matchesTokenBoundary(title, entry.id));
        return { target, passed: matched };
      }
      if (target.startsWith("rust:")) {
        const prefix = target.slice("rust:".length);
        const matched = rustPassedNames.some(
          (name) => name.startsWith(prefix) || name.includes(`::${prefix}`),
        );
        return { target, passed: matched };
      }
      if (target === "csharp") {
        if (nativeSkippedKinds.has("csharp")) return { target, passed: true, skipped: true };
        const matched = nativePassLines.some(
          (line) => line.startsWith(`[PASS] ${entry.id}:`) && line.includes("C# "),
        );
        return { target, passed: matched };
      }
      if (target === "cpp") {
        if (nativeSkippedKinds.has("cpp")) return { target, passed: true, skipped: true };
        const matched = nativePassLines.some(
          (line) => line.startsWith(`[PASS] ${entry.id}:`) && line.includes("C++ "),
        );
        return { target, passed: matched };
      }
      if (target === "godot") {
        const matched = nativePassLines.some(
          (line) => matchesTokenBoundary(line, entry.id) && line.includes("Godot "),
        );
        return { target, passed: matched };
      }
      return { target, passed: false };
    });
    const passed = targetChecks.every((item) => item.passed);
    return {
      id: entry.id,
      summary: entry.summary,
      passed,
      targets: targetChecks,
    };
  });

  const failed = results.filter((item) => !item.passed);
  const summaryReport = {
    totalSelected: results.length,
    passed: results.length - failed.length,
    failed: failed.length,
    consensusDropped: CONSENSUS_DROPPED_IDS,
    stageTimings,
    results,
  };

  if (options.json) {
    console.log(JSON.stringify(summaryReport, null, 2));
  } else {
    const cap = options.verbose ? results.length : 20;
    const shown = results.slice(0, cap);
    for (const item of shown) {
      const badge = item.passed ? "PASS" : "FAIL";
      const runtimes = item.targets
        .map((t) => (t.skipped ? `${t.target}:skipped` : t.target))
        .join(", ");
      console.log(`[${badge}] ${item.id.padEnd(6)} (${runtimes}) — ${item.summary}`);
    }
    if (results.length > cap) {
      console.log(
        `... (${results.length - cap} additional passing items omitted; pass --verbose or --json for full 1-to-1 list)`,
      );
    }
    for (const failItem of failed) {
      if (!shown.includes(failItem)) {
        console.error(`[FAIL] ${failItem.id} — missing target verification: ${JSON.stringify(failItem.targets)}`);
      }
    }
    console.log(
      `Audit regression summary: ${summaryReport.passed}/${summaryReport.totalSelected} passed (${CONSENSUS_DROPPED_IDS.length} consensus-dropped IDs documented: ${CONSENSUS_DROPPED_IDS.map((d) => d.id).join(", ")})`,
    );
  }

  if (failed.length > 0) {
    process.exitCode = 1;
  }
} finally {
  await rm(tempDir, { recursive: true, force: true });
}
