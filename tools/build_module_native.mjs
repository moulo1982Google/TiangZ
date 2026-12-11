import { spawnSync } from "node:child_process";
import { mkdir, readFile, writeFile, realpath, symlink, copyFile } from "node:fs/promises";
import path from "node:path";
import { createHash } from "node:crypto";
import { nativeRustWorkerDispatchName } from "@tiangz/native-language-core";
import { loadGameModuleCatalog } from "./game_module_catalog.mjs";
import { loadModuleNativeSchema, moduleNativeFingerprint, resolveBinaryWorkerBudgets } from "./module_native.mjs";
import { assertNativeDenoIdentity, assertNativeHostIdentity } from "./module_native_dependencies.mjs";

const root = path.resolve(import.meta.dirname, "..");
const args = process.argv.slice(2);
const profile = args.includes("--release") ? "release" : "debug";
const buildEnvironment = { ...process.env };
const hostTarget = /^host: (.+)$/m.exec(run("rustc", ["-vV"], { capture: true }))?.[1]?.trim();
if (!hostTarget) throw new Error("cannot determine Rust host target");
if (process.platform === "win32" && hostTarget.endsWith("-msvc")) {
  for (const name of ["CC", "CXX"]) {
    if (/^(?:gcc|g\+\+|cc|c\+\+)(?:\.exe)?$/i.test(path.basename(buildEnvironment[name] ?? ""))) {
      delete buildEnvironment[name];
      process.stdout.write(`[module-native-build] ignoring inherited GCC ${name} for the MSVC target\n`);
    }
  }
}
const index = args.indexOf("--modules-dir");
const catalog = await loadGameModuleCatalog({ projectRoot: root,
  modulesDirectory: path.resolve(root, index >= 0 ? args[index + 1] : process.env.TIANGZ_MODULES_DIR ?? "modules") });
const modules = catalog.modules.filter((module) => module.native);
if (!modules.length) { process.stdout.write("no module Native crates\n"); process.exit(0); }
const directory = path.join(root, "temp", "module-native-build", catalog.graphHash);
// 组合宿主与普通宿主同名，必须隔离输出；否则 Cargo fresh 会复用被另一构建覆盖的 TiangZ。
// Composite and plain hosts share a binary name; isolate outputs to prevent stale Cargo reuse after overwrites.
const targetDirectory = path.join(process.env.CARGO_TARGET_DIR ? path.resolve(root, process.env.CARGO_TARGET_DIR, "module-native") : path.join(root, "temp", "module-native-target"), catalog.graphHash);
await mkdir(directory, { recursive: true });
const fingerprint = await moduleNativeFingerprint(catalog);
const moduleEntries = await Promise.all(modules.map(async (module, index) => ({
  index,
  module,
  ...(await loadModuleNativeSchema(module)),
})));
const dependencies = [];
for (const { index, module } of moduleEntries) {
  const crateRoot = await realpath(module.native.crate);
  const metadata = run("cargo", ["metadata", "--format-version", "1", "--no-deps", "--manifest-path", path.join(crateRoot, "Cargo.toml")], { capture: true });
  const packages = JSON.parse(metadata).packages;
  const crate = packages.find((item) => path.resolve(item.manifest_path) === path.join(crateRoot, "Cargo.toml"));
  if (crate?.name !== module.native.crateName) throw new Error(`native crate name mismatch: ${module.id}`);
  if (crate.targets.some((target) => target.kind.includes("custom-build"))) throw new Error(`module Native crates cannot run custom build scripts: ${module.id}`);
  dependencies.push(`tiangz_module_${index} = { package = ${quote(module.native.crateName)}, path = ${quote(crateRoot)} }`);
}
const engineRealRoot = await realpath(root);
let manifest = await readFile(path.join(root, "Cargo.toml"), "utf8");
// 组合宿主必须以 path 依赖复用宿主 TiangZ(tiangz_transport) 库 crate，禁止再编译第二份 [lib] 导致 TLS 与类型身份分裂。
// Composite host must depend on the single TiangZ(tiangz_transport) lib crate instead of compiling a duplicate [lib] that splits TLS and TypeIds.
manifest = manifest.replace("[package]", `[package]\nautobins = false\nbuild = ${quote(path.join(root, "build.rs"))}`)
  .replace('name = "TiangZ"', 'name = "tiangz-module-host"')
  .replace(/\[lib\]\r?\nname = "tiangz_transport"\r?\npath = "src\/transport_lib\.rs"\r?\n?/, "")
  .replace('kcp = []', 'kcp = ["tiangz_transport/kcp"]')
  .replace("[dependencies]", `[dependencies]\ntiangz_transport = { package = "TiangZ", path = ${quote(engineRealRoot)}, default-features = false }\n${dependencies.join("\n")}`);
manifest += `\n[workspace]\n\n[[bin]]\nname = "TiangZ"\npath = ${quote(path.join(root, "src/main.rs"))}\n`;
await writeFile(path.join(directory, "Cargo.toml"), manifest);
const hasBinaryWorkers = moduleEntries.some((entry) => entry.binaryWorkers.length > 0);
const schemaAssertions = hasBinaryWorkers
  ? `const fn __tiangz_str_eq(a: &str, b: &str) -> bool { let (a, b) = (a.as_bytes(), b.as_bytes()); if a.len() != b.len() { return false; } let mut i = 0; while i < a.len() { if a[i] != b[i] { return false; } i += 1; } true }\n` +
    moduleEntries.filter((entry) => entry.binaryWorkers.length > 0).map(({ index, module, workerDescriptor }) => {
      const opChecks = workerDescriptor.operations.map((op, opIdx) =>
        `assert!(tiangz_module_${index}::generated::native_workers::WORKER_OPERATION_DESCRIPTORS[${opIdx}].op_id == ${op.opId}, "module ${module.id} worker opId mismatch; run codegen_module_native.mjs");\n` +
        `assert!(__tiangz_str_eq(tiangz_module_${index}::generated::native_workers::WORKER_OPERATION_DESCRIPTORS[${opIdx}].worker_name, ${quote(op.workerName)}), "module ${module.id} worker name mismatch; run codegen_module_native.mjs");\n` +
        `assert!(__tiangz_str_eq(tiangz_module_${index}::generated::native_workers::WORKER_OPERATION_DESCRIPTORS[${opIdx}].op_name, ${quote(op.opName)}), "module ${module.id} worker op name mismatch; run codegen_module_native.mjs");\n` +
        `assert!(__tiangz_str_eq(tiangz_module_${index}::generated::native_workers::WORKER_OPERATION_DESCRIPTORS[${opIdx}].schema_fingerprint, ${quote(op.schemaFingerprint)}), "module ${module.id} worker op schemaFingerprint mismatch; run codegen_module_native.mjs");`,
      ).join("\n");
      return `const _: () = {\n` +
        `assert!(__tiangz_str_eq(tiangz_module_${index}::generated::native_workers::WORKER_SCHEMA_FINGERPRINT, ${quote(workerDescriptor.schemaFingerprint)}), "module ${module.id} native_workers.rs schemaFingerprint mismatch; run codegen_module_native.mjs");\n` +
        `assert!(tiangz_module_${index}::generated::native_workers::WORKER_OPERATION_DESCRIPTORS.len() == ${workerDescriptor.operations.length}, "module ${module.id} native_workers.rs operation count mismatch; run codegen_module_native.mjs");\n` +
        `${opChecks}\n};\n`;
    }).join("")
  : "";
const bridge = path.join(directory, "bridge.rs");
await writeFile(bridge,
  `pub(crate) const FINGERPRINT: &str = ${quote(fingerprint)};\n` +
  schemaAssertions +
  `pub(crate) fn workers() -> Vec<crate::native_worker::WorkerSpec> { vec![${moduleEntries.flatMap(({ module, index, legacyWorkers }) => legacyWorkers.map(worker =>
    `crate::native_worker::WorkerSpec { name: ${quote(`${module.id}::${worker.name}`)}, capacity: ${worker.capacity}, max_input_bytes: ${worker.maxInputBytes}, max_output_bytes: ${worker.maxOutputBytes}, compute: tiangz_module_${index}::native_data::worker_${worker.name} }`)).join(",")}] }\n` +
  `pub(crate) fn binary_workers() -> Vec<crate::native_worker::BinaryWorkerSpec> { vec![${moduleEntries.flatMap(({ module, index, binaryWorkers }) => binaryWorkers.map(worker => {
    const { maxInFlightBytes, maxPendingDeliveries } = resolveBinaryWorkerBudgets(worker);
    const dispatchName = nativeRustWorkerDispatchName(worker.name);
    return `crate::native_worker::BinaryWorkerSpec { name: ${quote(`${module.id}::${worker.name}`)}, capacity: ${worker.capacity}, max_input_bytes: ${worker.maxInputBytes}, max_output_bytes: ${worker.maxOutputBytes}, max_in_flight_bytes: ${maxInFlightBytes}, max_pending_deliveries: ${maxPendingDeliveries}, compute: |input: Vec<u8>, cx: &crate::native_worker::WorkerContext| { let mod_cx = tiangz_module_${index}::generated::native_workers::WorkerContext::new(cx.cancel_flag()); tiangz_module_${index}::generated::native_workers::${dispatchName}(input, &mod_cx, ${worker.maxOutputBytes}).map_err(|err| crate::native_worker::WorkerError::from_code_str(err.code.as_str(), err.message)) } }`;
  })).join(",")}] }\n` +
  `pub(crate) fn extensions() -> Vec<deno_core::Extension> { vec![${modules.map((_, index) => `tiangz_module_${index}::extension()`).join(",")}] }\n` +
  `pub(crate) fn configure_project_root(root: &std::path::Path) -> anyhow::Result<()> { let _ = root; ${modules.map((module, index) => module.native.relative.configureProjectRoot ? `tiangz_module_${index}::configure_project_root(root).map_err(|error| anyhow::anyhow!("module {} resource root: {}", ${quote(module.id)}, error))?;` : "").join("\n")} Ok(()) }\n` +
  `pub(crate) fn bootstraps() -> &'static [(&'static str, &'static str)] { &[${modules.map((module, index) => `(${quote(module.id)}, tiangz_module_${index}::BOOTSTRAP)`).join(",")}] }\n`);
const lock = path.join(directory, "Cargo.lock");
try { await readFile(lock); } catch (error) {
  if (error.code !== "ENOENT") throw error;
  await writeFile(lock, await readFile(path.join(root, "Cargo.lock")));
}
const metadata = JSON.parse(run("cargo", ["metadata", "--format-version", "1", "--manifest-path", path.join(directory, "Cargo.toml"),
    "--filter-platform", hostTarget.trim(),
    ...(args.includes("--offline") ? ["--offline"] : []), ...(args.includes("--locked") ? ["--locked"] : [])], { capture: true }));
assertNativeDenoIdentity(metadata, modules);
assertNativeHostIdentity(metadata, await realpath(root));
if (process.platform === "win32") {
  const v8 = metadata.packages.find((item) => item.name === "v8");
  if (v8) {
    const rawSource = path.dirname(v8.manifest_path);
    const source = await realpath(rawSource);
    const link = path.join(targetDirectory, profile, "gn_root");
    const rawRoot = path.parse(rawSource).root.toLowerCase();
    const realRoot = path.parse(source).root.toLowerCase();
    const linkRoot = path.parse(link).root.toLowerCase();
    if (rawRoot !== linkRoot || realRoot !== linkRoot) {
      // Cargo 传入 v8 build.rs 的 CARGO_MANIFEST_DIR 保留原始盘符；若 .cargo 经目录联接跨盘，build.rs 仍会判定跨卷并尝试创建符号链接。
      // Cargo passes the uncanonicalized manifest root to v8's build.rs, so create gn_root whenever either the raw or real root crosses drives.
      await mkdir(path.dirname(link), { recursive: true });
      let existing;
      try { existing = await realpath(link); } catch (error) { if (error.code !== "ENOENT") throw error; }
      if (existing && existing !== source) throw new Error("Native build cache refers to another V8 version; use a fresh output directory");
      if (!existing) await symlink(source, link, "junction");
    }
  }
}
run("cargo", [args.includes("--check") ? "check" : "build", "--bin", "TiangZ", "--manifest-path", path.join(directory, "Cargo.toml"),
  "--target-dir", targetDirectory, ...(args.includes("--offline") ? ["--offline"] : []),
  ...(args.includes("--release") ? ["--release"] : []), ...(args.includes("--locked") ? ["--locked"] : [])], {
  env: { ...buildEnvironment, TIANGZ_ENGINE_ROOT: root, TIANGZ_MODULE_NATIVE_BRIDGE: bridge },
});
const binary = path.join(directory, "bin", profile, process.platform === "win32" ? "TiangZ.exe" : "TiangZ");
if (!args.includes("--check")) {
  await mkdir(path.dirname(binary), { recursive: true });
  await copyFile(path.join(targetDirectory, profile, path.basename(binary)), binary);
  await writeFile(path.join(directory, `${profile}.manifest.json`), JSON.stringify({
    formatVersion: 1, moduleGraphHash: catalog.graphHash, nativeModuleHash: fingerprint,
    binaryPath: path.relative(directory, binary).replaceAll(path.sep, "/"),
    binaryHash: createHash("sha256").update(await readFile(binary)).digest("hex"),
    cargoLockHash: createHash("sha256").update(await readFile(lock)).digest("hex"),
  }, null, 2) + "\n");
}
process.stdout.write(`[module-native-build] fingerprint=${fingerprint} ${args.includes("--check") ? "checked" : `output=${path.relative(root, binary)}`}\n`);

function quote(value) { return JSON.stringify(value.replaceAll(path.sep, "/")); }
function run(command, argumentsList, options = {}) {
  const result = spawnSync(command, argumentsList, { cwd: root, env: options.env ?? process.env,
    encoding: "utf8", maxBuffer: 32 * 1024 * 1024, stdio: options.capture ? ["ignore", "pipe", "pipe"] : "inherit", windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} failed: ${result.stderr ?? result.status}`);
  return result.stdout;
}
