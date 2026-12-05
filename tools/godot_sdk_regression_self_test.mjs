import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const requireGodot = process.env.TIANGZ_REQUIRE_GODOT === "1";

/**
 * 在不写入任何硬编码盘符路径的前提下探测 Godot 4 可执行文件。
 * Discovers a Godot 4 executable without embedding machine-specific drive paths.
 */
function findGodotBinary() {
  if (process.env.GODOT_BIN === "none") return undefined;
  if (process.env.GODOT_BIN && existsSync(process.env.GODOT_BIN)) {
    return process.env.GODOT_BIN;
  }
  const pathCandidates = process.platform === "win32"
    ? ["godot4.exe", "godot.exe", "Godot.exe"]
    : ["godot4", "godot"];
  const lookupCmd = process.platform === "win32" ? "where.exe" : "which";
  for (const name of pathCandidates) {
    const found = spawnSync(lookupCmd, [name], { encoding: "utf8", windowsHide: true });
    if (found.status === 0) {
      const firstLine = found.stdout.split(/\r?\n/).map((line) => line.trim()).find(Boolean);
      if (firstLine && existsSync(firstLine)) return firstLine;
    }
  }
  if (process.platform === "win32") {
    for (const envKey of ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]) {
      const base = process.env[envKey];
      if (!base) continue;
      for (const candidate of [
        path.join(base, "Godot", "Godot.exe"),
        path.join(base, "Godot", "godot.exe"),
      ]) {
        if (existsSync(candidate)) return candidate;
      }
    }
  }
  return undefined;
}

function killProcessTree(pid) {
  if (!pid) return;
  if (process.platform === "win32") {
    spawnSync("taskkill", ["/T", "/F", "/PID", String(pid)], {
      windowsHide: true,
      stdio: "ignore",
    });
    return;
  }
  try {
    process.kill(-pid, "SIGKILL");
  } catch (error) {
    if (error?.code !== "ESRCH") {
      try {
        process.kill(pid, "SIGKILL");
      } catch {
      }
    }
  }
}

function runProcess(executable, args, cwd = root) {
  return new Promise((resolve, reject) => {
    const child = spawn(executable, args, {
      cwd,
      windowsHide: true,
      detached: process.platform !== "win32",
      stdio: ["ignore", "pipe", "pipe"],
    });
    let output = "";
    let timedOut = false;
    let settled = false;
    let hardCloseTimer;
    const finishError = (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (hardCloseTimer) clearTimeout(hardCloseTimer);
      reject(err);
    };
    const timer = setTimeout(() => {
      timedOut = true;
      killProcessTree(child.pid);
      hardCloseTimer = setTimeout(() => {
        child.stdout?.destroy();
        child.stderr?.destroy();
        child.unref();
        finishError(new Error(`subprocess timed out: ${executable}`));
      }, 5_000);
      hardCloseTimer.unref?.();
    }, 30_000);
    child.stdout.on("data", (chunk) => { output += chunk; });
    child.stderr.on("data", (chunk) => { output += chunk; });
    child.once("error", (error) => {
      finishError(error);
    });
    child.once("close", (code, signal) => {
      clearTimeout(timer);
      if (hardCloseTimer) clearTimeout(hardCloseTimer);
      if (settled) return;
      settled = true;
      if (timedOut) {
        reject(new Error(`subprocess timed out: ${executable}\n${output}`));
      } else if (code !== 0) {
        reject(new Error(`subprocess exited with ${signal ?? code}:\n${output}`));
      } else {
        resolve(output);
      }
    });
  });
}

async function main() {
  const temporary = await mkdtemp(path.join(os.tmpdir(), "tiangz-godot-audit-"));
  let primaryError;
  try {
  const readerSource = await readFile(path.join(root, "client_sdk", "godot", "proto_reader.gd"), "utf8");
  const hostProtoSource = await readFile(
    path.join(root, "client_sdk", "godot", "generated", "tiangz_proto.gd"),
    "utf8",
  );
  assert.match(readerSource, /var corrupted:\s*bool\s*=\s*false/);
  assert.match(readerSource, /if shift == 63 and current > 1:/);
  assert.match(readerSource, /if length < 0 or length > data\.size\(\) - offset:/);
  assert.match(hostProtoSource, /"error":\s*1004/);
  assert.match(hostProtoSource, /"corrupted":\s*true/);

  const moduleRoot = path.join(temporary, "modules", "audit_cards");
  await mkdir(path.join(moduleRoot, "src", "model"), { recursive: true });
  await mkdir(path.join(moduleRoot, "src", "hotfix"), { recursive: true });
  await mkdir(path.join(moduleRoot, "proto"), { recursive: true });
  await writeFile(path.join(moduleRoot, "src", "model", "index.ts"), "export {};\n", "utf8");
  await writeFile(path.join(moduleRoot, "src", "hotfix", "index.ts"), "export {};\n", "utf8");
  await writeFile(
    path.join(moduleRoot, "proto", "AuditCards_C_21000.proto"),
    `syntax = "proto3";
package audit_cards;

//ResponseType S2C_AuditPing
// @ets.msg protocol=AuditCards method=Ping
message C2S_AuditPing // IRequest
{
  string text = 1;
}

message S2C_AuditPing // IResponse
{
  string greeting = 1;
}

message SignedNumbers {
  int32 delta = 1;
  int64 balance = 2;
  bytes raw = 3;
}

message EmptyMeta {
}

message CardDetail {
  uint32 card_id = 1;
  string title = 2;
}

message CardEnvelope {
  uint32 owner_id = 1;
  CardDetail primary = 2;
  repeated CardDetail deck = 3;
  EmptyMeta marker = 4;
}
`,
    "utf8",
  );
  await writeFile(
    path.join(moduleRoot, "tiangz.module.json"),
    `${JSON.stringify(
      {
        formatVersion: 1,
        id: "org.tiangz.audit.cards",
        version: "1.0.0",
        engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" },
        dependencies: [],
        capabilities: ["audit.cards"],
        entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
        protocol: {
          source: "proto",
          opcodeLock: "proto/opcode.lock.json",
          schemaLock: "proto/schema.lock.json",
          serverOutput: "src/model/generated/protocol",
          typescriptOutput: "generated/typescript",
          godotOutput: "generated/godot",
          godotClassName: "AuditCardsProto",
        },
      },
      null,
      2,
    )}\n`,
    "utf8",
  );

  await runProcess(process.execPath, [
    path.join(root, "tools", "codegen_module_protocol.mjs"),
    "--modules-dir",
    path.join(temporary, "modules"),
    "--update-locks",
  ]);

  const generatedGd = await readFile(
    path.join(moduleRoot, "generated", "godot", "AuditCardsProto.gd"),
    "utf8",
  );
  assert.match(generatedGd, /static func _decode_card_detail_from\(reader: ProtoReader\) -> Dictionary:/);
  assert.match(
    generatedGd,
    /if sub_reader\.corrupted:\s+reader\._fail\("corrupted nested CardDetail"\)\s+return \{\}/,
  );
  assert.match(generatedGd, /if reader\.corrupted:\s+return \{\}/);
  assert.match(generatedGd, /"error": 1004, "message": "corrupted protobuf payload", "corrupted": true/);

  const godot = findGodotBinary();
  if (!godot) {
    if (requireGodot) {
      throw new Error("Godot 4 binary not found while TIANGZ_REQUIRE_GODOT=1");
    }
    console.log("[STATIC] T-P0-3: Godot ProtoReader negative/overflow varint & empty-dict guards verified (Godot 4 binary absent; static assertions only)");
    console.log("[STATIC] F-02: Godot decode_error 1004 DecodeFailed corruption contract verified (Godot 4 binary absent; static assertions only)");
    console.log("[STATIC] F-03: Godot _decode_*_from nested corruption propagation verified (Godot 4 binary absent; static assertions only)");
    return;
  }

  const project = path.join(temporary, "godot-project");
  await mkdir(project, { recursive: true });
  await writeFile(
    path.join(project, "project.godot"),
    'config_version=5\n[application]\nconfig/name="TiangZ Godot Audit Regressions"\n',
    "utf8",
  );
  await writeFile(path.join(project, "AuditCardsProto.gd"), generatedGd, "utf8");
  await writeFile(
    path.join(project, "audit_regressions.gd"),
    `extends SceneTree
const Cards = preload("res://AuditCardsProto.gd")

func _test_t_p0_3() -> void:
\tvar neg_len := PackedByteArray([0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01])
\tassert(Cards.decode_c2s_audit_ping(neg_len) == {})
\tvar neg_skip := PackedByteArray([0x7a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01])
\tassert(Cards.decode_c2s_audit_ping(neg_skip) == {})
\tvar overflow_varint := PackedByteArray([0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02])
\tassert(Cards.decode_signed_numbers(overflow_varint) == {})
\tvar bad_wire := PackedByteArray([0x0b])
\tassert(Cards.decode_c2s_audit_ping(bad_wire) == {})
\tvar truncated_bytes := PackedByteArray([0x1a, 0x08, 0x01, 0x02])
\tassert(Cards.decode_signed_numbers(truncated_bytes) == {})
\tprint("[PASS] T-P0-3: Godot ProtoReader rejects negative/overflow varints, bad wire types, and truncated payloads with {}")

func _test_f_02() -> void:
\tassert(Cards.decode_rpc_id(PackedByteArray([0xd0, 0x05, 0x80])) == 0)
\tvar err_meta := Cards.decode_error(PackedByteArray([0xd0, 0x05, 0x2a, 0xe2, 0x05, 0x05, 0x61]))
\tassert(err_meta.get("rpc_id", 0) == 42)
\tassert(err_meta.get("error", 0) == 1004)
\tassert(err_meta.get("corrupted", false) == true)
\tprint("[PASS] F-02: Godot decode_error preserves parsed rpc_id and returns non-zero error 1004 on corrupted RPC reply")

func _test_f_03() -> void:
\tvar bad_single_nested := PackedByteArray([0x08, 0x07, 0x12, 0x04, 0x12, 0x0a, 0x61, 0x62])
\tassert(Cards.decode_card_envelope(bad_single_nested) == {})
\tvar bad_repeated_nested := PackedByteArray([0x08, 0x07, 0x1a, 0x02, 0x08, 0x01, 0x1a, 0x04, 0x12, 0x0a, 0x61, 0x62])
\tassert(Cards.decode_card_envelope(bad_repeated_nested) == {})
\tvar bad_empty_nested := PackedByteArray([0x08, 0x07, 0x22, 0x01, 0x0b])
\tassert(Cards.decode_card_envelope(bad_empty_nested) == {})
\tvar ok_envelope := Cards.decode_card_envelope(
\t\tCards.encode_card_envelope({
\t\t\t"owner_id": 9,
\t\t\t"primary": {"card_id": 1, "title": "Ace"},
\t\t\t"deck": [{"card_id": 2, "title": "King"}],
\t\t\t"marker": {},
\t\t})
\t)
\tassert(ok_envelope.get("owner_id", 0) == 9 and ok_envelope.primary.title == "Ace" and ok_envelope.marker == {})
\tprint("[PASS] F-03: Godot _decode_*_from propagates nested single/repeated/empty submessage corruption to top-level {}")

func _initialize() -> void:
\t_test_t_p0_3()
\t_test_f_02()
\t_test_f_03()
\tprint("GODOT_AUDIT_REGRESSIONS_ALL_OK")
\tquit()
`,
    "utf8",
  );

  const output = await runProcess(godot, [
    "--headless",
    "--path",
    project,
    "--script",
    "res://audit_regressions.gd",
    "--quit-after",
    "60",
  ]);
  if (!output.includes("GODOT_AUDIT_REGRESSIONS_ALL_OK") || /SCRIPT ERROR:/.test(output) || !/ERROR: ProtoReader:/.test(output)) {
    throw new Error(`Godot headless regression run failed:\n${output}`);
  }
  for (const line of output.split(/\r?\n/)) {
    if (line.startsWith("[PASS] ")) console.log(line);
  }
  } catch (error) {
    primaryError = error;
    throw error;
  } finally {
    try {
      await rm(temporary, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    } catch (cleanupError) {
      if (primaryError) {
        console.error(`[godot-audit] temp cleanup failed after primary error: ${cleanupError.message}`);
      } else {
        throw cleanupError;
      }
    }
  }
}

await main();
