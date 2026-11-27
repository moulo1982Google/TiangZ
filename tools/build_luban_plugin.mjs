import { spawnSync } from "node:child_process";
import { copyFile, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import process from "node:process";

import {
  lubanPluginAssembly,
  lubanPluginCodeTarget,
  lubanPluginManifestFile,
  lubanPluginRoot,
  lubanPluginSourceFiles,
  sha256,
  verifyLubanPlugin,
} from "./luban_plugin.mjs";

// 构建并登记 TiangZ 的 Luban 代码目标插件（需要 .NET 8 SDK）。DLL 预构建入库，生成器与 CI 只运行、不构建；
// 改插件源码后在本机执行本工具，把新 DLL 与 plugin.json 一起提交。
//   node tools/build_luban_plugin.mjs           构建、复制 DLL、重写 plugin.json
//   node tools/build_luban_plugin.mjs --check   只核对源文件与 DLL 的哈希与 plugin.json 一致（不需要 SDK）
//   node tools/build_luban_plugin.mjs --rebuild-check  在临时目录重建并与入库 DLL 逐字节比较（结果依赖 SDK 版本）
// Builds and records the TiangZ Luban code-target plugin (requires the .NET 8 SDK). The DLL is prebuilt and committed;
// the generator and CI only run it. After changing the plugin source, run this tool and commit the DLL with plugin.json.

const mode = process.argv[2];
if (mode === "--check") {
  const problems = await verifyLubanPlugin();
  if (problems.length > 0) fail(problems.join("\n"));
  process.stdout.write("[luban-plugin] plugin.json matches sources and DLL\n");
} else if (mode === "--rebuild-check") {
  const { dll, sdk } = await build();
  const committed = await readFile(path.join(lubanPluginRoot, `${lubanPluginAssembly}.dll`));
  if (!committed.equals(dll)) fail(`rebuilt DLL (${sha256(dll)}, SDK ${sdk}) differs from the committed DLL (${sha256(committed)})`);
  process.stdout.write(`[luban-plugin] rebuilt DLL is byte-identical (SDK ${sdk})\n`);
} else if (mode === undefined) {
  const { dll, sdk } = await build();
  await writeFile(path.join(lubanPluginRoot, `${lubanPluginAssembly}.dll`), dll);
  const sources = {};
  for (const file of lubanPluginSourceFiles) sources[file] = sha256(await readFile(path.join(lubanPluginRoot, file)));
  const manifest = {
    formatVersion: 1,
    codeTarget: lubanPluginCodeTarget,
    assembly: lubanPluginAssembly,
    lubanVersion: "4.10.2",
    dll: { file: `${lubanPluginAssembly}.dll`, sha256: sha256(dll), bytes: dll.length },
    sources,
    builtWith: { dotnetSdk: sdk },
  };
  await writeFile(lubanPluginManifestFile, `${JSON.stringify(manifest, null, 2)}\n`);
  process.stdout.write(`[luban-plugin] built ${lubanPluginAssembly}.dll sha256=${manifest.dll.sha256} (SDK ${sdk})\n`);
} else {
  fail(`unknown argument: ${mode}`);
}

// 在临时目录构建（obj 与输出都不落在仓库里），返回 DLL 字节与 SDK 版本。
// Builds in a temporary directory (neither obj nor output lands in the repository); returns the DLL bytes and SDK.
async function build() {
  const sdk = run("dotnet", ["--version"]).trim();
  const temporary = await mkdtemp(path.join(os.tmpdir(), "tiangz-luban-plugin-"));
  try {
    const output = path.join(temporary, "out");
    run("dotnet", [
      "build", path.join(lubanPluginRoot, "src", `${lubanPluginAssembly}.csproj`),
      "-c", "Release", "--nologo", "-v", "quiet",
      "-o", output,
      `-p:BaseIntermediateOutputPath=${path.join(temporary, "obj")}${path.sep}`,
    ]);
    const built = path.join(temporary, `${lubanPluginAssembly}.dll`);
    await copyFile(path.join(output, `${lubanPluginAssembly}.dll`), built);
    return { dll: await readFile(built), sdk };
  } finally {
    await rm(temporary, { recursive: true, force: true });
  }
}

function run(command, args) {
  const result = spawnSync(command, args, { encoding: "utf8", windowsHide: true, env: { ...process.env, DOTNET_CLI_TELEMETRY_OPTOUT: "1" } });
  if (result.error) fail(`cannot run ${command}: ${result.error.message} (requires the .NET 8 SDK)`);
  if (result.status !== 0) fail(`${command} ${args.join(" ")} failed (${result.status}):\n${result.stdout}${result.stderr}`);
  return result.stdout;
}

function fail(message) {
  process.stderr.write(`[luban-plugin] ${message}\n`);
  process.exit(1);
}
