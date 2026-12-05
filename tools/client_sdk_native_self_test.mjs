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
  const { timeoutMs = 120_000, isolateJobDir, ...spawnOptions } = options;
  const mergedEnv = {
    ...process.env,
    DOTNET_CLI_DO_NOT_USE_MSBUILD_SERVER: "1",
    MSBUILDDISABLENODEREUSE: "1",
    DOTNET_CLI_TELEMETRY_OPTOUT: "1",
    DOTNET_NOLOGO: "1",
    VSCMD_SKIP_SENDTELEMETRY: "1",
    ...spawnOptions.env,
  };
  let spawnCommand = command;
  let spawnArgs = args;
  if (isolateJobDir && process.platform === "win32") {
    // 将 MSVC 编译放在独立 Win32 Job 内执行，命令返回后关闭句柄回收 cl.exe 附带拉起的 vctip，不放宽外层矩阵检查。
    // Run MSVC compilation inside a scoped Win32 Job so cl.exe telemetry descendants exit when the compile command finishes.
    const windowsRoot = process.env.SystemRoot ?? process.env.windir;
    if (!windowsRoot || !path.isAbsolute(windowsRoot)) {
      throw new Error("SystemRoot is required for scoped Win32 MSVC execution");
    }
    const jobScript = path.join(isolateJobDir, "scoped_win32_job.ps1");
    writeFileSync(
      jobScript,
      `param(
  [Parameter(Mandatory=$true)][string]$Executable,
  [Parameter(Mandatory=$true)][string]$ArgumentsBase64,
  [Parameter(Mandatory=$true)][string]$WorkingDirectory,
  [Parameter(Mandatory=$true)][int]$TimeoutMs
)
$ErrorActionPreference = 'Stop'
$stepArgs = [string[]](ConvertFrom-Json -InputObject ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($ArgumentsBase64))))
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class TiangZScopedCompileJob {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct StartupInfo {
    public uint cb;
    public string reserved, desktop, title;
    public uint x, y, xSize, ySize, xChars, yChars, fill, flags;
    public ushort show, reservedSize;
    public IntPtr reservedBytes, input, output, error;
  }
  [StructLayout(LayoutKind.Sequential)]
  struct ProcessInfo { public IntPtr process, thread; public uint pid, tid; }
  [StructLayout(LayoutKind.Sequential)]
  struct BasicLimits {
    public long processTime, jobTime;
    public uint flags;
    public UIntPtr minWorkingSet, maxWorkingSet;
    public uint activeProcessLimit;
    public UIntPtr affinity;
    public uint priority, scheduling;
  }
  [StructLayout(LayoutKind.Sequential)]
  struct IoCounters { public ulong readOps, writeOps, otherOps, readBytes, writeBytes, otherBytes; }
  [StructLayout(LayoutKind.Sequential)]
  struct ExtendedLimits {
    public BasicLimits basic;
    public IoCounters io;
    public UIntPtr processMemory, jobMemory, peakProcessMemory, peakJobMemory;
  }
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool SetInformationJobObject(IntPtr job, int kind, IntPtr info, uint size);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CreateProcessW(string application, StringBuilder command, IntPtr processAttributes,
      IntPtr threadAttributes, bool inheritHandles, uint flags, IntPtr environment, string cwd,
      ref StartupInfo startup, out ProcessInfo process);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern uint ResumeThread(IntPtr thread);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool GetExitCodeProcess(IntPtr process, out uint exitCode);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool TerminateProcess(IntPtr process, uint exitCode);
  [DllImport("kernel32.dll")]
  static extern IntPtr GetStdHandle(int kind);
  [DllImport("kernel32.dll")]
  static extern bool CloseHandle(IntPtr handle);

  static string Quote(string value) {
    var result = new StringBuilder("\\"");
    int slashes = 0;
    foreach (char c in value) {
      if (c == '\\\\') { slashes++; continue; }
      if (c == '"') { result.Append('\\\\', slashes * 2 + 1); result.Append('"'); }
      else { result.Append('\\\\', slashes); result.Append(c); }
      slashes = 0;
    }
    result.Append('\\\\', slashes * 2);
    return result.Append('"').ToString();
  }

  public static int Run(string executable, string[] arguments, string cwd, uint timeoutMs) {
    IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
    if (job == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
    ProcessInfo proc = new ProcessInfo();
    bool assigned = false;
    try {
      var limits = new ExtendedLimits();
      limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
      int size = Marshal.SizeOf(typeof(ExtendedLimits));
      IntPtr mem = Marshal.AllocHGlobal(size);
      try {
        Marshal.StructureToPtr(limits, mem, false);
        if (!SetInformationJobObject(job, 9, mem, (uint)size))
          throw new Win32Exception(Marshal.GetLastWin32Error());
      } finally { Marshal.FreeHGlobal(mem); }
      var cmd = new StringBuilder(Quote(executable));
      foreach (string arg in arguments ?? new string[0]) cmd.Append(' ').Append(Quote(arg));
      var si = new StartupInfo();
      si.cb = (uint)Marshal.SizeOf(typeof(StartupInfo));
      si.flags = 0x100;
      si.input = GetStdHandle(-10); si.output = GetStdHandle(-11); si.error = GetStdHandle(-12);
      if (!CreateProcessW(null, cmd, IntPtr.Zero, IntPtr.Zero, true, 0x08000004, IntPtr.Zero, cwd, ref si, out proc))
        throw new Win32Exception(Marshal.GetLastWin32Error());
      if (!AssignProcessToJobObject(job, proc.process)) throw new Win32Exception(Marshal.GetLastWin32Error());
      assigned = true;
      if (ResumeThread(proc.thread) == uint.MaxValue) throw new Win32Exception(Marshal.GetLastWin32Error());
      uint wait = WaitForSingleObject(proc.process, timeoutMs);
      if (wait != 0) throw new Win32Exception(wait == 0x102 ? 1460 : Marshal.GetLastWin32Error());
      uint exitCode;
      if (!GetExitCodeProcess(proc.process, out exitCode)) throw new Win32Exception(Marshal.GetLastWin32Error());
      return unchecked((int)exitCode);
    } finally {
      if (!assigned && proc.process != IntPtr.Zero) TerminateProcess(proc.process, 1);
      CloseHandle(job);
      if (proc.thread != IntPtr.Zero) CloseHandle(proc.thread);
      if (proc.process != IntPtr.Zero) CloseHandle(proc.process);
    }
  }
}
'@
exit [TiangZScopedCompileJob]::Run($Executable, $stepArgs, $WorkingDirectory, [uint32]$TimeoutMs)
`,
      "utf8",
    );
    spawnCommand = path.join(windowsRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
    spawnArgs = [
      "-NoLogo",
      "-NoProfile",
      "-NonInteractive",
      "-ExecutionPolicy",
      "Bypass",
      "-File",
      jobScript,
      "-Executable",
      command,
      "-ArgumentsBase64",
      Buffer.from(JSON.stringify(args)).toString("base64"),
      "-WorkingDirectory",
      spawnOptions.cwd ?? root,
      "-TimeoutMs",
      String(timeoutMs),
    ];
  }
  const result = spawnSync(spawnCommand, spawnArgs, {
    cwd: root,
    encoding: "utf8",
    windowsHide: true,
    timeout: timeoutMs,
    ...spawnOptions,
    env: mergedEnv,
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
      ], { isolateJobDir: tempDir });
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
        runChecked(process.env.ComSpec ?? "cmd.exe", ["/d", "/c", batPath], { isolateJobDir: tempDir });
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
