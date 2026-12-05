import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const strictToolchains =
  process.env.GITHUB_ACTIONS === "true" || process.env.TIANGZ_REQUIRE_NATIVE_SDKS === "1";
const requireGodot = process.env.TIANGZ_REQUIRE_GODOT === "1";

function runChecked(command, args, options = {}) {
  const { timeoutMs = 120_000, ...spawnOptions } = options;
  const result = spawnSync(command, args, {
    cwd: root,
    encoding: "utf8",
    windowsHide: true,
    timeout: timeoutMs,
    ...spawnOptions,
    env: {
      ...process.env,
      DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER: "1",
      MSBUILDDISABLENODEREUSE: "1",
      DOTNET_CLI_TELEMETRY_OPTOUT: "1",
      DOTNET_NOLOGO: "1",
      VSCMD_SKIP_SENDTELEMETRY: "1",
      ...spawnOptions.env,
    },
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(
      `command failed (exit ${result.status}): ${command} ${args.join(" ")}\n${result.stdout ?? ""}\n${result.stderr ?? ""}`,
    );
  }
  return `${result.stdout ?? ""}\n${result.stderr ?? ""}`;
}

function hasCommand(name) {
  const lookup = process.platform === "win32" ? "where.exe" : "which";
  const res = spawnSync(lookup, [name], { encoding: "utf8", windowsHide: true });
  return res.status === 0;
}

function findWindowsVcVars64() {
  for (const envKey of ["ProgramFiles(x86)", "ProgramFiles"]) {
    const base = process.env[envKey];
    if (!base) continue;
    const vswhere = path.join(base, "Microsoft Visual Studio", "Installer", "vswhere.exe");
    if (!existsSync(vswhere)) continue;
    const query = spawnSync(
      vswhere,
      [
        "-latest",
        "-products",
        "*",
        "-requires",
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        "-property",
        "installationPath",
      ],
      { encoding: "utf8", windowsHide: true },
    );
    if (query.status !== 0) continue;
    const installDir = query.stdout.split(/\r?\n/).map((line) => line.trim()).find(Boolean);
    if (!installDir) continue;
    const vcvars = path.join(installDir, "VC", "Auxiliary", "Build", "vcvars64.bat");
    if (existsSync(vcvars)) return vcvars;
  }
  return undefined;
}

function hasDotnetSdk8Plus() {
  const cmd = process.platform === "win32" ? "dotnet.exe" : "dotnet";
  if (!hasCommand(cmd)) return false;
  const res = spawnSync(cmd, ["--list-sdks"], {
    encoding: "utf8",
    windowsHide: true,
    env: { ...process.env, DOTNET_CLI_TELEMETRY_OPTOUT: "1", DOTNET_NOLOGO: "1" },
  });
  if (res.status !== 0) return false;
  return (res.stdout ?? "")
    .split(/\r?\n/)
    .some((line) => {
      const match = /^(\d+)\./.exec(line.trim());
      return match !== null && Number(match[1]) >= 8;
    });
}

function findBuiltDll(directory, targetFileName) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const full = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      const nested = findBuiltDll(full, targetFileName);
      if (nested) return nested;
    } else if (entry.isFile() && entry.name === targetFileName) {
      return full;
    }
  }
  return undefined;
}

function runCSharpRegressions(tempDir) {
  if (!hasDotnetSdk8Plus()) {
    if (strictToolchains) throw new Error(".NET 8+ SDK is required in CI / strict mode");
    console.log("[SKIP] C# SDK regressions skipped (.NET 8+ SDK not installed; runtime-only or absent)");
    return;
  }
  const project = path.join(
    root,
    "tools",
    "csharp_sdk_regression_tests",
    "TiangZ.Client.RegressionTests.csproj",
  );
  const artifactsDir = path.join(tempDir, "csharp-artifacts");
  runChecked(
    "dotnet",
    [
      "build",
      project,
      "-c",
      "Release",
      "--artifacts-path",
      artifactsDir,
      "--disable-build-servers",
      "-p:UseSharedCompilation=false",
      "-nodeReuse:false",
      "-warnaserror",
      "--nologo",
      "-v",
      "quiet",
    ],
    { timeoutMs: 240_000 },
  );
  const dllPath = findBuiltDll(path.join(artifactsDir, "bin"), "TiangZ.Client.RegressionTests.dll");
  assert.ok(dllPath, `built TiangZ.Client.RegressionTests.dll not found under ${artifactsDir}`);
  const output = runChecked("dotnet", [dllPath]);
  for (const expectedId of ["T-P0-4", "T-P1-8", "F-01", "F-05", "F-06", "F-13"]) {
    assert.match(output, new RegExp(`\\[PASS\\] ${expectedId}:`), `missing C# pass line for ${expectedId}`);
  }
  for (const line of output.split(/\r?\n/)) {
    if (line.startsWith("[PASS] ")) console.log(line);
  }
}

function runCppRegressions(tempDir) {
  const includeDir = path.join(root, "client_sdk", "cpp", "include");
  const sourceFile = path.join(root, "tools", "cpp_sdk_regression_tests", "rpc_socket_regressions.cpp");
  const exePath = path.join(
    tempDir,
    process.platform === "win32" ? "rpc_socket_regressions.exe" : "rpc_socket_regressions",
  );

  let compiled = false;
  if (process.platform === "win32") {
    if (hasCommand("cl.exe")) {
      runChecked("cl.exe", [
        "/nologo",
        "/std:c++20",
        "/EHsc",
        "/W4",
        "/WX",
        `/I${includeDir}`,
        sourceFile,
        `/Fe:${exePath}`,
        `/Fo:${path.join(tempDir, "rpc_socket_regressions.obj")}`,
      ]);
      compiled = true;
    } else {
      const vcvars = findWindowsVcVars64();
      if (vcvars) {
        const objPath = path.join(tempDir, "rpc_socket_regressions.obj");
        const batPath = path.join(tempDir, "build_cpp_regressions.cmd");
        writeFileSync(
          batPath,
          `@echo off\r\nset "VSCMD_SKIP_SENDTELEMETRY=1"\r\ncall "${vcvars}" >nul || exit /b 1\r\nset "VSCMD_ARG_TGT_ARCH="\r\nset "VSCMD_ARG_HOST_ARCH="\r\ncl.exe /nologo /std:c++20 /EHsc /W4 /WX /I "${includeDir}" "${sourceFile}" /Fe:"${exePath}" /Fo:"${objPath}"\r\n`,
          "utf8",
        );
        runChecked(process.env.ComSpec ?? "cmd.exe", ["/d", "/c", batPath]);
        compiled = true;
      }
    }
  }

  if (!compiled) {
    const extraFlags =
      process.platform !== "win32" && process.platform !== "darwin" ? ["-pthread"] : [];
    for (const compiler of ["c++", "g++", "clang++"]) {
      if (!hasCommand(process.platform === "win32" ? `${compiler}.exe` : compiler)) continue;
      runChecked(compiler, [
        "-std=c++20",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-I",
        includeDir,
        sourceFile,
        ...extraFlags,
        "-o",
        exePath,
      ]);
      compiled = true;
      break;
    }
  }

  if (!compiled) {
    if (strictToolchains) throw new Error("C++20 compiler is required in CI / strict mode");
    console.log("[SKIP] C++20 SDK regressions skipped (C++20 compiler not found)");
    return;
  }

  const output = runChecked(exePath, []);
  for (const expectedId of ["T-P0-4", "T-P1-8", "F-04"]) {
    assert.match(output, new RegExp(`\\[PASS\\] ${expectedId}:`), `missing C++ pass line for ${expectedId}`);
  }
  for (const line of output.split(/\r?\n/)) {
    if (line.startsWith("[PASS] ")) console.log(line);
  }
}

function runGodotRegressions() {
  const output = runChecked(process.execPath, [
    path.join(root, "tools", "godot_sdk_regression_self_test.mjs"),
  ]);
  let usedStaticFallback = false;
  for (const expectedId of ["T-P0-3", "F-02", "F-03"]) {
    const passPattern = new RegExp(`^\\[PASS\\] ${expectedId}:`, "m");
    const staticPattern = new RegExp(`^\\[STATIC\\] ${expectedId}:`, "m");
    if (passPattern.test(output)) continue;
    if (staticPattern.test(output)) {
      if (requireGodot) {
        throw new Error(`Godot ${expectedId} ran static fallback only while TIANGZ_REQUIRE_GODOT=1`);
      }
      usedStaticFallback = true;
      continue;
    }
    throw new Error(`missing Godot verification output for ${expectedId}:\n${output}`);
  }
  for (const line of output.split(/\r?\n/)) {
    if (line.startsWith("[PASS] ") || line.startsWith("[STATIC] ")) console.log(line);
  }
  return usedStaticFallback;
}

const tempDir = await mkdtemp(path.join(os.tmpdir(), "tiangz-native-sdk-audit-"));
try {
  runCSharpRegressions(tempDir);
  runCppRegressions(tempDir);
  const godotStaticOnly = runGodotRegressions();
  console.log(
    godotStaticOnly
      ? "client SDK native regressions passed (Godot verification: static-only; set GODOT_BIN for headless runtime)"
      : "client SDK native & Godot audit regressions passed",
  );
} finally {
  await rm(tempDir, { recursive: true, force: true });
}
