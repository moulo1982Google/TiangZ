import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { access, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { build } from "esbuild";
import { runInNewContext } from "node:vm";
import { checkModuleModelExports } from "./check_module_model_exports.mjs";
import { loadGameModuleCatalog } from "./game_module_catalog.mjs";
import { moduleNativeFingerprint } from "./module_native.mjs";

const root = path.resolve(import.meta.dirname, "..");
const hostMetadataResult=spawnSync('cargo',['metadata','--format-version','1','--no-deps','--offline','--locked'],{cwd:root,encoding:'utf8',windowsHide:true});
assert.equal(hostMetadataResult.status,0,hostMetadataResult.stderr);
const hostPackage=JSON.parse(hostMetadataResult.stdout).packages.find(item=>path.resolve(item.manifest_path)===path.join(root,'Cargo.toml'));
function hostRequirement(name){
  const dependency=hostPackage?.dependencies.find(item=>item.name===name&&item.kind===null);
  assert(dependency,`host dependency not found: ${name}`);
  return JSON.stringify(dependency.req);
}
const fixture = path.join(root, "temp", "module-native-fixture");
const modules = path.join(fixture, "modules");
for (const name of ["left", "right"]) {
  const directory = path.join(modules, name);
  for (const folder of ["src/model", "src/hotfix", "native", "rust/src"]) await mkdir(path.join(directory, folder), { recursive: true });
  await writeFile(path.join(directory, "tiangz.module.json"), JSON.stringify({
    formatVersion: 1, id: `org.example.${name}`, version: "1.0.0",
    engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" }, dependencies: [],
    entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
    native: { source: "native", crate: "rust", crateName: `module_native_${name}`,
      generatedRust: "rust/src/generated", generatedTypeScript: "src/model/generated/native",
      workers: [{ name: "compute", capacity: 2, maxInputBytes: 256, maxOutputBytes: 256 }] },
  }));
  await writeFile(path.join(directory, "src/model/index.ts"),
    `import { defineGameModule } from "#tiangz/core";\ndefineGameModule({id: "org.example.${name}", version: "1.0.0"});\n`);
  await writeFile(path.join(directory, "src/hotfix/index.ts"), "export {};\n");
  await writeFile(path.join(directory, "tsconfig.json"), JSON.stringify({
    compilerOptions: { target: "ES2022", module: "ES2022", moduleResolution: "Bundler", strict: true,
      skipLibCheck: true, experimentalDecorators: true }, include: ["src/**/*.ts"],
  }));
  await writeFile(path.join(directory, "native/Counter.native"), `namespace fixture;
abstract entity Entity { readonly id: u32; @transient readonly instanceId: u32; }
@typeId(100)
entity Counter extends Entity { value: u32 = 1; }
@typeId(101)
entity OtherCounter extends Entity { value: u32 = 2; }
op EntityCreate(entityType: u32, values: f64[]): u32;
op EntityDestroy(handle: u32): void;
op EntityGetNumber(handle: u32, field: u32): f64;
op EntitySetNumber(handle: u32, field: u32, value: f64): void;
op Add(left: u32, right: u32): u32;
`);
  await writeFile(path.join(directory, "rust/Cargo.toml"), `[package]
name = "module_native_${name}"
version = "1.0.0"
edition = "2024"
[dependencies]
deno_core = ${hostRequirement('deno_core')}
deno_error = ${hostRequirement('deno_error')}
`);
  await writeFile(path.join(directory, "rust/src/lib.rs"), `pub mod generated;
pub mod native_data;
pub use generated::{extension, BOOTSTRAP};
`);
  await writeFile(path.join(directory, "rust/src/native_data.rs"), `use deno_core::{op2, OpState};
pub fn worker_compute(input: String) -> Result<String, String> { Ok(format!("${name}:{}", input)) }
use deno_error::JsErrorBox;
use crate::generated::native_data::{NativeEntityData, create_entity, get_entity_number, set_entity_number};
#[derive(Default)]
struct Store(Vec<Option<NativeEntityData>>);
fn store(state: &mut OpState) -> &mut Store {
    if !state.has::<Store>() { state.put(Store::default()); }
    state.borrow_mut::<Store>()
}
#[op2(fast)]
pub fn op_native_entity_create(state: &mut OpState, entity_type: u32, #[buffer] values: &[f64]) -> Result<u32, JsErrorBox> {
    let entity = create_entity(entity_type, values).map_err(JsErrorBox::generic)?;
    let store = store(state);
    let handle = u32::try_from(store.0.len() + 1).map_err(|_| JsErrorBox::generic("handles exhausted"))?;
    store.0.push(Some(entity));
    Ok(handle)
}
#[op2(fast)]
pub fn op_native_entity_destroy(state: &mut OpState, handle: u32) -> Result<(), JsErrorBox> {
    let slot = store(state).0.get_mut(handle.wrapping_sub(1) as usize).ok_or_else(|| JsErrorBox::generic("stale handle"))?;
    slot.take().ok_or_else(|| JsErrorBox::generic("stale handle"))?;
    Ok(())
}
#[op2(fast)]
pub fn op_native_entity_get_number(state: &mut OpState, handle: u32, field: u32) -> Result<f64, JsErrorBox> {
    let entity = store(state).0.get(handle.wrapping_sub(1) as usize).and_then(Option::as_ref).ok_or_else(|| JsErrorBox::generic("stale handle"))?;
    get_entity_number(entity, field).ok_or_else(|| JsErrorBox::generic("unknown field"))
}
#[op2(fast)]
pub fn op_native_entity_set_number(state: &mut OpState, handle: u32, field: u32, value: f64) -> Result<(), JsErrorBox> {
    let entity = store(state).0.get_mut(handle.wrapping_sub(1) as usize).and_then(Option::as_mut).ok_or_else(|| JsErrorBox::generic("stale handle"))?;
    set_entity_number(entity, field, value).map_err(JsErrorBox::generic)
}
#[op2(fast)]
pub fn op_native_add(left: u32, right: u32) -> u32 { left + right ${name === "right" ? "+ 100" : ""} }
`);
}
// 纯异步二进制 Worker 模块（无同步 op、无具体实体），验证 v2 二进制帧生成、指纹与 V8↔Rust 全链路。
// Pure async binary worker module (no sync ops or concrete entities) exercising v2 codegen, fingerprinting, and V8↔Rust interop.
const workerV2Dir = path.join(modules, "worker_v2");
for (const folder of ["src/model", "src/hotfix", "native", "rust/src"]) await mkdir(path.join(workerV2Dir, folder), { recursive: true });
await writeFile(path.join(workerV2Dir, "tiangz.module.json"), JSON.stringify({
  formatVersion: 1, id: "org.example.worker-v2", version: "1.0.0",
  engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" }, dependencies: [],
  entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
  native: {
    source: "native", crate: "rust", crateName: "module_native_worker_v2",
    generatedRust: "rust/src/generated", generatedTypeScript: "src/model/generated/native",
    workers: [{
      name: "simulation",
      capacity: 2,
      maxInputBytes: 256,
      maxOutputBytes: 256,
      maxInflightBytes: 8192,
      maxPendingDeliveries: 16,
    }],
  },
}));
await writeFile(path.join(workerV2Dir, "src/model/index.ts"),
  `import { defineGameModule } from "#tiangz/core";\nimport { NativeWorkers } from "./generated/native/NativeWorkers";\nexport { NativeWorkers };\ndefineGameModule({ id: "org.example.worker-v2", version: "1.0.0", modelExports: { NativeWorkers } });\n`);
await writeFile(path.join(workerV2Dir, "src/hotfix/index.ts"), "export {};\n");
await writeFile(path.join(workerV2Dir, "tsconfig.json"), JSON.stringify({
  compilerOptions: { target: "ES2022", module: "ES2022", moduleResolution: "Bundler", strict: true,
    skipLibCheck: true, experimentalDecorators: true }, include: ["src/**/*.ts"],
}));
await writeFile(path.join(workerV2Dir, "native/Simulation.native"), `namespace worker_v2;
abstract entity Entity { readonly id: u32; @transient readonly instanceId: u32; }
worker simulation {
  @opId(7) op score(count: u32, data: bytes): u32;
  @opId(8) op holdUntilCancelled(tag: u32, hold: bool): u32;
  @opId(9) op executionLog(): f64[];
}
`);
await writeFile(path.join(workerV2Dir, "rust/Cargo.toml"), `[package]
name = "module_native_worker_v2"
version = "1.0.0"
edition = "2024"
[dependencies]
deno_core = ${hostRequirement('deno_core')}
`);
await writeFile(path.join(workerV2Dir, "rust/src/lib.rs"), `pub mod generated;
pub mod native_data;
pub use generated::{extension, BOOTSTRAP};
`);
await writeFile(path.join(workerV2Dir, "rust/src/native_data.rs"), `use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use crate::generated::native_workers::{WorkerContext, WorkerError, simulation};

static EXECUTED_HOLD_TAGS: OnceLock<Mutex<Vec<f64>>> = OnceLock::new();

pub fn worker_simulation_score(
    input: simulation::ScoreInput,
    _cx: &WorkerContext,
) -> Result<simulation::ScoreOutput, WorkerError> {
    let sum: u32 = input.data.iter().map(|&byte| u32::from(byte)).sum();
    Ok(input.count.saturating_mul(1000).saturating_add(sum))
}

pub fn worker_simulation_hold_until_cancelled(
    input: simulation::HoldUntilCancelledInput,
    cx: &WorkerContext,
) -> Result<simulation::HoldUntilCancelledOutput, WorkerError> {
    EXECUTED_HOLD_TAGS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(f64::from(input.tag));
    if input.hold {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if cx.is_cancelled() {
                return Err(WorkerError::cancelled());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        return Err(WorkerError::unavailable("hold timed out without cooperative cancellation"));
    }
    Ok(input.tag)
}

pub fn worker_simulation_execution_log(
    _input: simulation::ExecutionLogInput,
    _cx: &WorkerContext,
) -> Result<simulation::ExecutionLogOutput, WorkerError> {
    let tags = EXECUTED_HOLD_TAGS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    Ok(tags)
}
`);
run(process.execPath, ["tools/codegen_module_native.mjs", "--modules-dir", modules]);
run(process.execPath, ["tools/codegen_module_native.mjs", "--modules-dir", modules, "--check"]);
run(process.execPath, ["tools/typecheck_game_modules.mjs", "--modules-dir", modules]);
// 兼容回归：旧字符串 Worker 模块不生成 native_workers.rs / NativeWorkerOps.ts，二进制 Worker 模块正常产出并导出。
// Compatibility check: legacy string-only modules emit no binary worker files, while binary worker modules emit both.
for (const name of ["left", "right"]) {
  await assert.rejects(access(path.join(modules, name, "rust/src/generated/native_workers.rs")));
  await assert.rejects(access(path.join(modules, name, "src/model/generated/native/NativeWorkerOps.ts")));
}
await access(path.join(workerV2Dir, "rust/src/generated/native_workers.rs"));
await access(path.join(workerV2Dir, "src/model/generated/native/NativeWorkerOps.ts"));
assert.match(await readFile(path.join(workerV2Dir, "rust/src/generated/mod.rs"), "utf8"), /pub mod native_workers;/);
// 验证 22B 黄金向量在生成的 TS 编码器下精确匹配设计基线（opId=7, count=2, data=[0xAA, 0xBB]）。
// Verify the generated TS encoder emits the exact 22-byte golden vector for opId=7, count=2, data=[0xAA, 0xBB].
{
  const workerBundle = await build({
    entryPoints: [path.join(workerV2Dir, "src/model/generated/native/NativeWorkerOps.ts")],
    bundle: true, format: "iife", globalName: "WorkerV2Ops", write: false, logLevel: "silent",
  });
  const vmCtx = { Uint8Array, Float64Array, DataView };
  runInNewContext(workerBundle.outputFiles[0].text, vmCtx);
  const frame = vmCtx.WorkerV2Ops.encodeSimulationScoreRequest({ count: 2, data: new Uint8Array([0xAA, 0xBB]) });
  assert.deepEqual([...frame], [
    0x02, 0x00, 0x00, 0x00,
    0x07, 0x00, 0x00, 0x00,
    0x0A, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00,
    0xAA, 0xBB,
  ]);
}
// 负例校验 1：.native 声明的 worker 未在 tiangz.module.json native.workers 登记时必须拒绝。
// Negative check 1: reject undeclared .native worker bindings missing from tiangz.module.json native.workers.
{
  const undeclaredRoot = path.join(fixture, "extra-undeclared");
  await rm(undeclaredRoot, { recursive: true, force: true });
  const badMod = path.join(undeclaredRoot, "bad");
  for (const folder of ["src/model", "src/hotfix", "native", "rust/src"]) await mkdir(path.join(badMod, folder), { recursive: true });
  await writeFile(path.join(badMod, "tiangz.module.json"), JSON.stringify({
    formatVersion: 1, id: "org.example.bad-worker", version: "1.0.0",
    engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" }, dependencies: [],
    entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
    native: {
      source: "native", crate: "rust", crateName: "module_native_bad_worker",
      generatedRust: "rust/src/generated", generatedTypeScript: "src/model/generated/native",
      workers: [{ name: "declared_only", capacity: 1, maxInputBytes: 64, maxOutputBytes: 64 }],
    },
  }));
  await writeFile(path.join(badMod, "src/model/index.ts"), 'import { defineGameModule } from "#tiangz/core";\ndefineGameModule({ id: "org.example.bad-worker", version: "1.0.0" });\n');
  await writeFile(path.join(badMod, "src/hotfix/index.ts"), "export {};\n");
  await writeFile(path.join(badMod, "native/Bad.native"), "namespace bad;\nabstract entity Entity { readonly id: u32; @transient readonly instanceId: u32; }\nworker ghost {\n  @opId(1) op ping(): u32;\n}\n");
  await writeFile(path.join(badMod, "rust/Cargo.toml"), '[package]\nname="module_native_bad_worker"\nversion="1.0.0"\nedition="2024"\n');
  await writeFile(path.join(badMod, "rust/src/lib.rs"), "");
  const badCodegen = spawnSync(process.execPath, ["tools/codegen_module_native.mjs", "--modules-dir", undeclaredRoot],
    { cwd: root, encoding: "utf8", windowsHide: true });
  assert.notEqual(badCodegen.status, 0);
  assert.match(badCodegen.stdout + badCodegen.stderr, /not found in tiangz\.module\.json native\.workers/);
}
// 负例校验 2：清单可选预算越界与未知字段仍被 game_module_catalog 严格拒绝。
// Negative check 2: reject invalid optional worker budget bounds and unknown keys in game_module_catalog.
{
  const invalidBudgetRoot = path.join(fixture, "extra-invalid-budget");
  await rm(invalidBudgetRoot, { recursive: true, force: true });
  const badMod = path.join(invalidBudgetRoot, "bad");
  for (const folder of ["src/model", "src/hotfix", "native", "rust/src"]) await mkdir(path.join(badMod, folder), { recursive: true });
  await writeFile(path.join(badMod, "src/model/index.ts"), 'export {};\n');
  await writeFile(path.join(badMod, "src/hotfix/index.ts"), "export {};\n");
  await writeFile(path.join(badMod, "rust/Cargo.toml"), '[package]\nname="bad_budget"\nversion="1.0.0"\nedition="2024"\n');
  await writeFile(path.join(badMod, "rust/src/lib.rs"), "");
  for (const badWorker of [
    { name: "sim", capacity: 1, maxInputBytes: 64, maxOutputBytes: 64, maxInflightBytes: 0 },
    { name: "sim", capacity: 1, maxInputBytes: 64, maxOutputBytes: 64, maxPendingDeliveries: 16_385 },
    { name: "sim", capacity: 1, maxInputBytes: 64, maxOutputBytes: 64, unknownOption: 1 },
  ]) {
    await writeFile(path.join(badMod, "tiangz.module.json"), JSON.stringify({
      formatVersion: 1, id: "org.example.bad-budget", version: "1.0.0",
      engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" }, dependencies: [],
      entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
      native: {
        source: "native", crate: "rust", crateName: "bad_budget",
        generatedRust: "rust/src/generated", generatedTypeScript: "src/model/generated/native",
        workers: [badWorker],
      },
    }));
    await assert.rejects(loadGameModuleCatalog({ projectRoot: root, modulesDirectory: invalidBudgetRoot }));
  }
}
// 混合模块校验：同一模块内同时包含同步 op、旧字符串 Worker 与二进制 Worker，通过代码生成、类型检查与 Model 导出探针。
// Mixed module check: sync op + legacy string worker + binary worker in one module passes codegen, typecheck, and Model export probe.
{
  const mixedRoot = path.join(fixture, "extra-mixed");
  await rm(mixedRoot, { recursive: true, force: true });
  const mixedMod = path.join(mixedRoot, "mixed");
  for (const folder of ["src/model", "src/hotfix", "native", "rust/src"]) await mkdir(path.join(mixedMod, folder), { recursive: true });
  await writeFile(path.join(mixedMod, "tiangz.module.json"), JSON.stringify({
    formatVersion: 1, id: "org.example.mixed", version: "1.0.0",
    engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" }, dependencies: [],
    entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
    native: {
      source: "native", crate: "rust", crateName: "module_native_mixed",
      generatedRust: "rust/src/generated", generatedTypeScript: "src/model/generated/native",
      workers: [
        { name: "legacy", capacity: 1, maxInputBytes: 64, maxOutputBytes: 64 },
        { name: "sim", capacity: 2, maxInputBytes: 128, maxOutputBytes: 128 },
      ],
    },
  }));
  await writeFile(path.join(mixedMod, "src/model/index.ts"),
    `import { defineGameModule } from "#tiangz/core";\nimport { NativeWorkers } from "./generated/native/NativeWorkers";\nexport { NativeWorkers };\ndefineGameModule({ id: "org.example.mixed", version: "1.0.0", modelExports: { NativeWorkers } });\n`);
  await writeFile(path.join(mixedMod, "src/hotfix/index.ts"), "export {};\n");
  await writeFile(path.join(mixedMod, "tsconfig.json"), JSON.stringify({
    compilerOptions: { target: "ES2022", module: "ES2022", moduleResolution: "Bundler", strict: true,
      skipLibCheck: true, experimentalDecorators: true }, include: ["src/**/*.ts"],
  }));
  await writeFile(path.join(mixedMod, "native/Mixed.native"), `namespace mixed;
abstract entity Entity { readonly id: u32; @transient readonly instanceId: u32; }
op Ping(value: u32): u32;
worker sim {
  @opId(1) op echo(value: u32): u32;
}
`);
  await writeFile(path.join(mixedMod, "rust/Cargo.toml"), `[package]\nname="module_native_mixed"\nversion="1.0.0"\nedition="2024"\n[dependencies]\ndeno_core=${hostRequirement('deno_core')}\n`);
  await writeFile(path.join(mixedMod, "rust/src/lib.rs"), "");
  run(process.execPath, ["tools/codegen_module_native.mjs", "--modules-dir", mixedRoot]);
  run(process.execPath, ["tools/codegen_module_native.mjs", "--modules-dir", mixedRoot, "--check"]);
  run(process.execPath, ["tools/typecheck_game_modules.mjs", "--modules-dir", mixedRoot]);
  const probeOk = await checkModuleModelExports({ modulesDirectory: mixedRoot });
  assert.equal(probeOk.ok, true, JSON.stringify(probeOk));
  await writeFile(path.join(mixedMod, "src/model/index.ts"),
    `import { defineGameModule } from "#tiangz/core";\nimport { NativeWorkers } from "./generated/native/NativeWorkers";\nNativeWorkers.sim.echo.submit({ value: 1 });\ndefineGameModule({ id: "org.example.mixed", version: "1.0.0", modelExports: { NativeWorkers } });\n`);
  const probeUnavailable = await checkModuleModelExports({ modulesDirectory: mixedRoot });
  assert.equal(probeUnavailable.status, "unavailable", JSON.stringify(probeUnavailable));
  assert.equal(probeUnavailable.diagnostics[0].code, "tiangz.model.check-unavailable");
}
const catalog = await loadGameModuleCatalog({ projectRoot: root, modulesDirectory: modules });
const original = await moduleNativeFingerprint(catalog);
// 变更 .native worker opId 必须改变构建指纹。 / Changing a .native worker opId must change the build fingerprint.
const simNativeFile = path.join(workerV2Dir, "native/Simulation.native");
const simNativeOrig = await readFile(simNativeFile, "utf8");
await writeFile(simNativeFile, simNativeOrig.replace("@opId(7)", "@opId(77)"));
assert.notEqual(await moduleNativeFingerprint(catalog), original);
await writeFile(simNativeFile, simNativeOrig);
const leftFile = path.join(modules, "left/rust/src/native_data.rs");
const left = await readFile(leftFile, "utf8");
await writeFile(leftFile, left + "\n// changed native source\n");
assert.notEqual(await moduleNativeFingerprint(catalog), original);
await writeFile(leftFile, left);
const context = { Deno: { core: { ops: {} } }, Uint8Array, Float64Array };
for (const name of ["left", "right"]) {
  context.Deno.core.ops[`org.example.${name}::op_native_add`] = (left, right) => left + right + (name === "right" ? 100 : 0);
  const bootstrap = await readFile(path.join(modules, name, "rust/src/generated/native_ops_bootstrap.js"), "utf8");
  runInNewContext(bootstrap, context);
  const bundle = await build({ entryPoints: [path.join(modules, name, "src/model/generated/native/NativeOps.ts")],
    bundle: true, format: "iife", globalName: "ModuleApi", write: false, logLevel: "silent" });
  runInNewContext(bundle.outputFiles[0].text, context);
  assert.equal(context.ModuleApi.NativeOps.Add(2, 3), name === "right" ? 105 : 5);
}
const bundles = path.join(fixture, "dist");
run(process.execPath, ["tools/build_runtime_bundles.mjs", "--modules-dir", modules, "--out-dir", bundles]);
const model = await readFile(path.join(bundles, "model.js"), "utf8");
const hostContext = { TextEncoder, TextDecoder, console, setTimeout, clearTimeout };
assert.throws(() => runInNewContext(model, { ...hostContext }), /Native binary does not match Model/);
runInNewContext(model, { ...hostContext, __tiangzModuleNativeFingerprint: original });
await writeFile(leftFile, left + "\n// incompatible source change\n");
const rejected = spawnSync(process.execPath, ["tools/build_runtime_bundles.mjs", "--modules-dir", modules, "--out-dir", bundles, "--hotfix-only"],
  { cwd: root, encoding: "utf8", windowsHide: true });
await writeFile(leftFile, left);
assert.notEqual(rejected.status, 0);
assert.match(rejected.stdout + rejected.stderr, /Model source changed/);
if (process.argv.includes("--rust")) {
  const incompatible=path.join(fixture,'incompatible-deno-core');
  await mkdir(path.join(incompatible,'src'),{recursive:true});
  await writeFile(path.join(incompatible,'Cargo.toml'),'[package]\nname="deno_core"\nversion="0.0.0"\nedition="2024"\n');
  await writeFile(path.join(incompatible,'src/lib.rs'),'pub struct Extension;\n');
  const leftCargo=path.join(modules,'left/rust/Cargo.toml');
  const validCargo=await readFile(leftCargo,'utf8');
  try {
    await writeFile(leftCargo,validCargo.replace(/^deno_core = .*$/m,`deno_core = { path = ${JSON.stringify(incompatible.replaceAll(path.sep,'/'))} }`));
    const mismatch=spawnSync(process.execPath,['tools/build_module_native.mjs','--modules-dir',modules,'--check','--offline'],{cwd:root,encoding:'utf8',windowsHide:true});
    assert.notEqual(mismatch.status,0);
    assert.match(mismatch.stdout+mismatch.stderr,/Native dependency mismatch: org.example.left/);
  } finally { await writeFile(leftCargo,validCargo); }
  run(process.execPath, ["tools/build_module_native.mjs", "--modules-dir", modules, "--offline"]);
  const output = path.join(root, "temp/module-native-build", catalog.graphHash);
  const assertions = [];
  for (const name of ["left", "right"]) {
    const result = await build({ stdin: { contents:
      `export { NativeOps } from "./NativeOps"; export { NativeCounterRef } from "./NativeCounterRef"; export { NativeWorkers } from "./NativeWorkers";`,
      resolveDir: path.join(modules, name, "src/model/generated/native"), loader: "ts" },
      bundle: true, format: "iife", globalName: name, write: false });
    assertions.push(result.outputFiles[0].text);
  }
  {
    const result = await build({ stdin: { contents:
      `export * from "./NativeWorkers";`,
      resolveDir: path.join(workerV2Dir, "src/model/generated/native"), loader: "ts" },
      bundle: true, format: "iife", globalName: "workerV2", write: false });
    assertions.push(result.outputFiles[0].text);
  }
  assertions.push(`
    function check(value, message) { if (!value) throw new Error(message || "module Native runtime assertion failed"); }
    check(left.NativeOps.Add(2, 3) === 5 && right.NativeOps.Add(2, 3) === 105, "sync NativeOps.Add mismatch");
    const a = left.NativeCounterRef.Create({id: 1, instanceId: 2, value: 11});
    const b = right.NativeCounterRef.Create({id: 1, instanceId: 2, value: 22});
    check(a.Handle === b.Handle && a.value === 11 && b.value === 22, "entity create mismatch");
    a.value = 33; check(a.value === 33 && b.value === 22, "entity write isolation mismatch");
    const stale = a.Handle; a.Dispose(); a.Dispose();
    let rejected = false; try { left.NativeOps.EntityGetNumber(stale, 3); } catch { rejected = true; }
    check(rejected && b.value === 22, "stale handle rejection mismatch"); b.Dispose();
    check(Object.keys(left.NativeOps.NativeRefMetrics()).length === 0, "left ref metrics not empty");
    check(Object.keys(right.NativeOps.NativeRefMetrics()).length === 0, "right ref metrics not empty");
    globalThis.workerAcceptanceDone = false;
    globalThis.workerAcceptance = (async () => {
      // 1) 传统双模块字符串 Worker 回归（与二进制 Worker 同宿主共存）。
      // 1) Legacy dual-module string worker regression coexisting in the same host as binary v2 workers.
      const results = await Promise.all([left.NativeWorkers.compute.call('a'), right.NativeWorkers.compute.call('b')]);
      check(results[0] === 'left:a' && results[1] === 'right:b', "legacy string worker results mismatch");
      await Promise.all([left.NativeWorkers.compute.drain(), right.NativeWorkers.compute.drain()]);
      check(!left.NativeWorkers.compute.stats().accepting && left.NativeWorkers.compute.stats().completed === 1, "legacy drain stats mismatch");
      let legacyRejected = false;
      try { await right.NativeWorkers.compute.call('closed'); } catch { legacyRejected = true; }
      check(legacyRejected, "legacy worker must reject after drain");

      // 2) 二进制 v2 22B 黄金向量端到端往返：TS 编码 -> V8 ops -> Rust Worker 线程解帧/分派/计算 -> V8 解码。
      // 2) Binary v2 22-byte golden vector end-to-end round-trip across V8 ops and Rust worker thread.
      const goldenReq = workerV2.encodeSimulationScoreRequest({ count: 2, data: new Uint8Array([0xAA, 0xBB]) });
      const expectedGolden = [
        0x02, 0x00, 0x00, 0x00,
        0x07, 0x00, 0x00, 0x00,
        0x0A, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00,
        0xAA, 0xBB,
      ];
      check(goldenReq.length === 22 && expectedGolden.every((byte, idx) => goldenReq[idx] === byte), "22B golden vector mismatch");
      const scoreResult = await workerV2.NativeWorkers.simulation.score.call({ count: 2, data: new Uint8Array([0xAA, 0xBB]) });
      check(scoreResult === 2 * 1000 + 0xAA + 0xBB, "golden score round-trip mismatch: " + scoreResult);

      // 3) submit 同步参数校验抛错 vs call 转为 rejected Promise。
      // 3) submit throws synchronously on invalid argument vs call returning a rejected Promise.
      let syncSubmitErr = null;
      try {
        workerV2.NativeWorkers.simulation.score.submit({ count: -1, data: new Uint8Array(0) });
      } catch (err) {
        syncSubmitErr = err;
      }
      check(syncSubmitErr instanceof workerV2.NativeWorkerError && syncSubmitErr.code === "INVALID_ARGUMENT", "submit must throw INVALID_ARGUMENT synchronously");
      let callThrewSync = false;
      let callPromise;
      try {
        callPromise = workerV2.NativeWorkers.simulation.score.call({ count: -1, data: new Uint8Array(0) });
      } catch {
        callThrewSync = true;
      }
      check(!callThrewSync && callPromise instanceof Promise, "call must not throw synchronously");
      let callRejectErr = null;
      try {
        await callPromise;
      } catch (err) {
        callRejectErr = err;
      }
      check(callRejectErr instanceof workerV2.NativeWorkerError && callRejectErr.code === "INVALID_ARGUMENT", "call must reject with INVALID_ARGUMENT");

      // 4) cancel() 三态（removed 排队撤单 0 次执行且立即释放名额、requested 运行中协作取消、tooLate 已完成）。
      // 4) cancel() three states: removed (queued, 0 executions, immediate slot reuse), requested (running cooperative cancel), tooLate (completed).
      const sim = workerV2.NativeWorkers.simulation;
      const taskRunning = sim.holdUntilCancelled.submit({ tag: 101, hold: true });
      for (let i = 0; i < 2000 && !sim.stats().running; i++) {
        await Deno.core.ops.op_test_sleep_ms(1);
      }
      check(sim.stats().running && sim.stats().pending === 1, "taskRunning failed to enter running state");

      const taskQueued = sim.holdUntilCancelled.submit({ tag: 102, hold: false });
      check(sim.stats().pending === 2, "taskQueued must occupy second slot");

      // capacity=2 已满，验证 OVERLOADED 拒绝后再通过 removed 撤单当场释放名额。
      // capacity=2 is full; verify OVERLOADED then free the slot immediately via removed cancel.
      let overloadedErr = null;
      try {
        sim.holdUntilCancelled.submit({ tag: 999, hold: false });
      } catch (err) {
        overloadedErr = err;
      }
      check(overloadedErr instanceof workerV2.NativeWorkerError && overloadedErr.code === "OVERLOADED", "expected OVERLOADED while full");

      const ackQueued = taskQueued.cancel();
      check(ackQueued === "removed", "expected removed for queued cancel, got " + ackQueued);
      check(sim.stats().pending === 1 && sim.stats().cancelled === 1, "removed cancel must immediately decrement pending and increment cancelled");

      // 利用刚释放的槽位立刻入队 taskFollowup。
      // Immediately reuse the freed slot for taskFollowup.
      const taskFollowup = sim.holdUntilCancelled.submit({ tag: 103, hold: false });
      check(sim.stats().pending === 2, "freed slot must accept taskFollowup immediately");

      const ackRunning = taskRunning.cancel();
      check(ackRunning === "requested", "expected requested for running cancel, got " + ackRunning);

      let queuedErr = null;
      try { await taskQueued.result; } catch (err) { queuedErr = err; }
      check(queuedErr instanceof workerV2.NativeWorkerError && queuedErr.code === "CANCELLED", "queued cancelled task must reject with CANCELLED");

      let runningErr = null;
      try { await taskRunning.result; } catch (err) { runningErr = err; }
      check(runningErr instanceof workerV2.NativeWorkerError && runningErr.code === "CANCELLED", "running cancelled task must reject with CANCELLED");

      const followupResult = await taskFollowup.result;
      check(followupResult === 103, "followup task result mismatch: " + followupResult);

      const ackTooLate = taskFollowup.cancel();
      check(ackTooLate === "tooLate", "expected tooLate after completion, got " + ackTooLate);

      const executedTags = await sim.executionLog.call();
      check(executedTags instanceof Float64Array, "executionLog must return Float64Array");
      check(executedTags.length === 2 && executedTags[0] === 101 && executedTags[1] === 103,
        "queued cancelled tag 102 must have 0 executions; got " + Array.from(executedTags).join(","));

      // 5) drain() 不可逆排空与后续拒绝（DRAINING）。
      // 5) Irreversible drain() and subsequent DRAINING rejection.
      await sim.drain();
      const postDrainStats = sim.stats();
      check(!postDrainStats.accepting && postDrainStats.pending === 0 && postDrainStats.cancelled === 2 && postDrainStats.completed === 4,
        "unexpected post-drain binary stats: " + JSON.stringify(postDrainStats));

      let drainSubmitErr = null;
      try { sim.score.submit({ count: 1, data: new Uint8Array([1]) }); } catch (err) { drainSubmitErr = err; }
      check(drainSubmitErr instanceof workerV2.NativeWorkerError && drainSubmitErr.code === "DRAINING", "submit after drain must throw DRAINING");

      let drainCallErr = null;
      try { await sim.score.call({ count: 1, data: new Uint8Array([1]) }); } catch (err) { drainCallErr = err; }
      check(drainCallErr instanceof workerV2.NativeWorkerError && drainCallErr.code === "DRAINING", "call after drain must reject with DRAINING");

      globalThis.workerAcceptanceDone = true;
    })();
  `);
  await writeFile(path.join(output, "acceptance.js"), assertions.join("\n"));
  await writeFile(path.join(output, "acceptance.rs"), `
    #[allow(dead_code)]
    #[path = ${JSON.stringify(path.join(root, "src/native_worker.rs").replaceAll(path.sep, "/"))}]
    mod native_worker;
    // native_worker 完成任务时通过 crate::host_wake 叫醒主循环。 / native_worker wakes the loop through crate::host_wake.
    #[allow(dead_code)]
    #[path = ${JSON.stringify(path.join(root, "src/host_wake.rs").replaceAll(path.sep, "/"))}]
    mod host_wake;
    #[allow(dead_code)]
    mod module_native {
      include!("bridge.rs");
    }

    #[deno_core::op2]
    async fn op_test_sleep_ms(ms: u32) {
      tokio::time::sleep(std::time::Duration::from_millis(u64::from(ms))).await;
    }

    deno_core::extension!(
      acceptance_test_ops,
      ops = [op_test_sleep_ms],
    );

    #[tokio::main(flavor = "current_thread")]
    async fn main() {
      let registry = native_worker::Registry::new_with_binary(
        module_native::workers(),
        module_native::binary_workers(),
        native_worker::ProcessBudgetConfig::default(),
      ).unwrap();
      let mut extensions = vec![
        native_worker::native_workers::init(),
        acceptance_test_ops::init(),
      ];
      extensions.extend(module_native::extensions());
      let mut runtime = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
        extensions,
        op_metrics_factory_fn: Some(registry.delivery_metrics()),
        ..Default::default()
      });
      runtime.op_state().borrow_mut().put(registry);
      for (id, bootstrap) in module_native::bootstraps() {
        runtime.execute_script(*id, *bootstrap).unwrap();
      }
      runtime.execute_script("acceptance", include_str!("acceptance.js")).unwrap();
      runtime.run_event_loop(Default::default()).await.unwrap();
      runtime.execute_script("verify-done", r#"
        if (!globalThis.workerAcceptanceDone) throw new Error("workerAcceptance did not finish");
      "#).unwrap();
      let state = runtime.op_state();
      let borrowed = state.borrow();
      let reg = borrowed.borrow::<native_worker::Registry>();
      assert_eq!(reg.pending(), 0, "Registry::pending() must be 0 after drain and V8 delivery");
      let budget = reg.budget_snapshot();
      assert_eq!(budget.in_flight_bytes, 0, "process in_flight_bytes budget must return to 0");
      assert_eq!(budget.pending_deliveries, 0, "process pending_deliveries budget must return to 0");
      for (name, stats) in reg.snapshot() {
        assert!(!stats.accepting, "worker {name} must be drained");
        assert_eq!(stats.pending, 0, "worker {name} pending must be 0");
        assert_eq!(stats.in_flight_bytes, 0, "worker {name} in_flight_bytes must be 0");
        assert_eq!(stats.pending_deliveries, 0, "worker {name} pending_deliveries must be 0");
      }
      println!("two module legacy + binary v2 Native V8 runtime acceptance passed");
    }
  `);
  const manifest = path.join(output, "Cargo.toml");
  await writeFile(manifest, await readFile(manifest, "utf8") + '\n[[bin]]\nname = "module-native-acceptance"\npath = "acceptance.rs"\n');
  run("cargo", ["run", "--offline", "--manifest-path", manifest, "--target-dir", path.join(process.env.CARGO_TARGET_DIR ? path.join(process.env.CARGO_TARGET_DIR, "module-native") : path.join(root, "temp/module-native-target"), catalog.graphHash), "--bin", "module-native-acceptance"],
    { ...process.env, TIANGZ_ENGINE_ROOT: root, TIANGZ_MODULE_NATIVE_BRIDGE: path.join(output, "bridge.rs") });
}
process.stdout.write("module Native self-test passed\n");

function run(command, args, env = process.env) {
  env = { ...env };
  if (process.platform === "win32") for (const name of ["CC", "CXX"]) if (/^(gcc|g\+\+)(\.exe)?$/i.test(path.basename(env[name] ?? ""))) delete env[name];
  const result = spawnSync(command, args, { cwd: root, env, stdio: "inherit", windowsHide: true });
  if (result.error) throw result.error;
  assert.equal(result.status, 0, `${command} failed`);
}
