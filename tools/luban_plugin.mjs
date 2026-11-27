import { createHash } from "node:crypto";
import { copyFile, cp, readFile } from "node:fs/promises";
import path from "node:path";

// 收录的官方 Luban 与 TiangZ 代码目标插件的位置和暂存方式。官方收录目录保持原样：每次运行时把它复制到调用方的
// 暂存目录，再放入插件 DLL 与依赖登记，用 `dotnet exec --additional-deps` 运行暂存目录里的 Luban.dll。
// Locations of the vendored official Luban and the TiangZ code-target plugin, and how they are staged. The vendored
// directory stays untouched: each run copies it into the caller's staging directory, adds the plugin DLL and its deps
// registration, and runs the staged Luban.dll through `dotnet exec --additional-deps`.

const root = path.resolve(import.meta.dirname, "..");
export const lubanRoot = path.join(root, "tools", "third_party", "luban", "4.10.2");
export const lubanPluginRoot = path.join(root, "tools", "third_party", "luban", "plugins", "tiangz-typescript-json");
export const lubanPluginManifestFile = path.join(lubanPluginRoot, "plugin.json");
export const lubanPluginCodeTarget = "tiangz-typescript-json";
export const lubanPluginAssembly = "Luban.TiangZ";
// 插件登记的源文件（相对插件目录）；构建工具与自测按同一份清单核对哈希。
// Plugin source files (relative to the plugin directory); the build tool and self-tests hash the same list.
export const lubanPluginSourceFiles = [
  "Luban.TiangZ.deps.json",
  "src/Luban.TiangZ.csproj",
  "src/TiangZTypescriptJsonCodeTarget.cs",
];

/**
 * 核对插件目录与 plugin.json 一致：源文件与 DLL 的 SHA-256 都要相同。返回问题列表，空数组表示一致。
 * Checks the plugin directory against plugin.json: source files and the DLL must match their SHA-256. Returns the
 * problems found; an empty array means consistent.
 */
export async function verifyLubanPlugin() {
  const manifest = JSON.parse(await readFile(lubanPluginManifestFile, "utf8"));
  const problems = [];
  if (manifest.codeTarget !== lubanPluginCodeTarget) problems.push(`codeTarget=${manifest.codeTarget}`);
  if (manifest.assembly !== lubanPluginAssembly) problems.push(`assembly=${manifest.assembly}`);
  const recorded = Object.keys(manifest.sources ?? {}).sort();
  if (JSON.stringify(recorded) !== JSON.stringify([...lubanPluginSourceFiles].sort())) {
    problems.push(`sources=${recorded.join(",")}`);
  }
  for (const file of lubanPluginSourceFiles) {
    const actual = sha256(await readFile(path.join(lubanPluginRoot, file)));
    if (manifest.sources?.[file] !== actual) problems.push(`${file} sha256=${actual} recorded=${manifest.sources?.[file]}`);
  }
  const dll = await readFile(path.join(lubanPluginRoot, `${lubanPluginAssembly}.dll`));
  if (manifest.dll?.sha256 !== sha256(dll)) problems.push(`${lubanPluginAssembly}.dll sha256=${sha256(dll)} recorded=${manifest.dll?.sha256}`);
  if (manifest.dll?.bytes !== dll.length) problems.push(`${lubanPluginAssembly}.dll bytes=${dll.length} recorded=${manifest.dll?.bytes}`);
  return problems;
}

/**
 * 把官方 Luban 复制到 stagingDirectory/luban 并放入插件；插件与 plugin.json 不一致时抛错，不运行未登记的 DLL。
 * 返回 `{ command, args, codeTarget }`：在 args 后追加 Luban 参数（`-c` 用 codeTarget）即可运行。
 * Copies the official Luban into stagingDirectory/luban and adds the plugin; throws if the plugin does not match
 * plugin.json so an unrecorded DLL never runs. Returns `{ command, args, codeTarget }`: append the Luban arguments
 * (with `-c codeTarget`) to args to run it.
 */
export async function stageLubanWithPlugin(stagingDirectory) {
  const problems = await verifyLubanPlugin();
  if (problems.length > 0) {
    throw new Error(`Luban plugin does not match ${path.relative(root, lubanPluginManifestFile)}: ${problems.join("; ")}; `
      + "rebuild it with node tools/build_luban_plugin.mjs");
  }
  const staged = path.join(stagingDirectory, "luban");
  // dereference：Linux 发布构建把 4.10.2 换成指向镜像内收录目录的符号链接，必须复制真实文件，不能把插件写进链接目标。
  // dereference: the Linux release builder replaces 4.10.2 with a symlink; copy real files so the plugin never lands in the link target.
  await cp(lubanRoot, staged, { recursive: true, dereference: true, errorOnExist: true, force: false });
  const deps = path.join(staged, `${lubanPluginAssembly}.deps.json`);
  await copyFile(path.join(lubanPluginRoot, `${lubanPluginAssembly}.dll`), path.join(staged, `${lubanPluginAssembly}.dll`));
  await copyFile(path.join(lubanPluginRoot, `${lubanPluginAssembly}.deps.json`), deps);
  return {
    command: "dotnet",
    args: ["exec", "--additional-deps", deps, path.join(staged, "Luban.dll")],
    codeTarget: lubanPluginCodeTarget,
  };
}

export function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}
