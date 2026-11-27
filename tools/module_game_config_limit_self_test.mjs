import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import process from "node:process";
import ts from "typescript";

import { lubanPluginRoot, lubanRoot, stageLubanWithPlugin, verifyLubanPlugin } from "./luban_plugin.mjs";

// 回归 Luban/Scriban 单模板输出上限（官方默认 1,048,576 字符，TiangZ 插件代码目标显式提高到 8,388,608）：
// 插件目标在小夹具上与官方目标逐字节相同；超过官方上限的服务端与客户端表集合必须完整生成并通过类型检查；
// 任一目标超过插件上限时生成器必须失败且两端已发布产物都不被覆盖，而不是以 0 退出留下截断的 schema.ts。
// Regression for the Luban/Scriban single-template output limit (1,048,576 characters by default, raised
// explicitly to 8,388,608 by the TiangZ plugin code target): the plugin target matches the official one byte for
// byte on a small fixture; server and client table sets beyond the official limit must generate completely and
// type-check; when either target exceeds the plugin limit the generator must fail without overwriting any
// published output instead of exiting 0 with a truncated schema.ts.

const root = path.resolve(import.meta.dirname, "..");
const temporary = await mkdtemp(path.join(os.tmpdir(), "tiangz-module-config-limit-"));
const moduleRoot = path.join(temporary, "modules", "large");
const fieldsPerBean = 40;
const officialLimit = 1_048_576;
const schemaTemplateDir = path.join(root, "tools", "third_party", "luban", "server-templates");
// 超过插件上限所需的表数：去注释模板下每张夹具表约 6,200 字符，1,500 张约 930 万。
// Tables needed to exceed the plugin limit: about 6,200 characters per fixture table without comments, ~9.3M for 1,500.
const overflowTables = 1_500;

try {
  // 插件与登记一致，且插件与生成器的上限是同一个数。 / The plugin matches its record and both limits agree.
  assert.deepEqual(await verifyLubanPlugin(), []);
  const pluginSource = await readFile(path.join(lubanPluginRoot, "src", "TiangZTypescriptJsonCodeTarget.cs"), "utf8");
  assert.match(pluginSource, /public const int TemplateOutputLimit = 8_388_608;/);
  assert.match(pluginSource, /ctx\.LimitToString = TemplateOutputLimit;/);
  assert.match(await readFile(path.join(root, "tools", "codegen_module_game_config.mjs"), "utf8"),
    /const lubanTemplateOutputLimit = 8_388_608;/);

  await writeModule(moduleRoot);
  const plugin = await stageLubanWithPlugin(path.join(temporary, "staged"));
  const official = { command: "dotnet", args: [path.join(lubanRoot, "Luban.dll")], codeTarget: "typescript-json" };

  // 小夹具上插件目标与官方目标逐字节相同：官方带注释模板与 --customTemplateDir 去注释模板两种都比。
  // On a small fixture the plugin target is byte-identical to the official one, with both template sets.
  await writeTables(moduleRoot, 20);
  for (const templateDir of [undefined, schemaTemplateDir]) {
    for (const target of ["server", "client"]) {
      const expected = runLuban(official, target, templateDir);
      const actual = runLuban(plugin, target, templateDir);
      const label = `${target} with the ${templateDir ? "comment-free" : "official"} template`;
      assert.ok(expected.length > 0 && !expected.toString("utf8").trimEnd().endsWith("..."), `small fixture truncated: ${label}`);
      assert.ok(actual.equals(expected), `plugin output differs from the official target: ${label}`);
    }
  }

  // 170 张表在去注释模板下也超过官方上限：官方目标截断，生成器（插件目标）必须完整生成。
  // 170 tables exceed the official limit even without comments: the official target truncates, the generator must not.
  await writeTables(moduleRoot, 170);
  for (const target of ["server", "client"]) {
    const truncated = runLuban(official, target, schemaTemplateDir).toString("utf8").replaceAll("\r\n", "\n");
    assert.ok(truncated.trimEnd().endsWith("..."), `official target no longer truncates the ${target} fixture`);
  }
  const generated = runCodegen();
  assert.equal(generated.status, 0, generated.output);
  assert.doesNotMatch(generated.output, /warning: \S+ schema\.ts has/, "170 tables are far below 90% of the plugin limit");
  const schemaFile = path.join(moduleRoot, "src", "model", "generated", "config", "schema.ts");
  const clientSchemaFile = path.join(moduleRoot, "generated", "client", "code", "schema.ts");
  const schema = await readFile(schemaFile, "utf8");
  const clientSchema = await readFile(clientSchemaFile, "utf8");
  for (const [target, text] of [["server", schema], ["client", clientSchema]]) {
    assert.ok(text.length > officialLimit, `${target} schema does not exceed the official limit (${text.length})`);
    assert.ok(text.includes("this._TbBean169.resolve(this)"), `${target} Tables.resolve is incomplete`);
    assert.ok(!text.includes("/**"), `${target} schema still carries comment blocks`);
    assert.ok(!text.trimEnd().endsWith("..."), `${target} schema is truncated`);
  }
  assertTypeChecks(schemaFile);
  assertTypeChecks(clientSchemaFile);

  const checked = runCodegen("--check");
  assert.equal(checked.status, 0, checked.output);
  // 服务端清单的 sourceFingerprint 随表定义变化，只要服务端被重新发布就会不同；schema 相同时靠它发现部分发布。
  // The server manifest's sourceFingerprint follows the table definitions, so any republish changes it.
  const manifests = await readManifests();

  // 只有客户端超过插件上限：服务端 170 张仍可生成，但整次生成必须失败且两端产物都不变。
  // Only the client exceeds the plugin limit: the 170 server tables fit, yet the whole run must fail and keep both outputs.
  await writeTables(moduleRoot, 170, overflowTables - 170);
  const clientOverflow = runCodegen();
  assert.notEqual(clientOverflow.status, 0, "truncated client schema was accepted");
  assert.match(clientOverflow.output, /generated client schema\.ts was truncated at \d+ characters/);
  assert.equal(await readFile(schemaFile, "utf8"), schema, "client failure replaced the published server schema");
  assert.equal(await readFile(clientSchemaFile, "utf8"), clientSchema, "client failure replaced the published client schema");
  assert.deepEqual(await readManifests(), manifests, "client failure republished a manifest");

  await writeTables(moduleRoot, overflowTables);
  const overflow = runCodegen();
  assert.notEqual(overflow.status, 0, "truncated schema was accepted");
  assert.match(overflow.output, /generated server schema\.ts was truncated at \d+ characters/);
  assert.equal(await readFile(schemaFile, "utf8"), schema, "failed generation replaced the published schema");
  assert.equal(await readFile(clientSchemaFile, "utf8"), clientSchema, "failed generation replaced the published client schema");
  assert.deepEqual(await readManifests(), manifests, "failed generation republished a manifest");
} finally {
  await rm(temporary, { recursive: true, force: true });
}

process.stdout.write("module game config limit self-test passed\n");

// 读取两端已发布的版本清单。 / Read both published manifests.
async function readManifests() {
  return Promise.all(["game_config/generated", "generated/client/data"].map((directory) =>
    readFile(path.join(moduleRoot, directory, "module-game-config.manifest.json"), "utf8")));
}

async function writeModule(target) {
  await Promise.all([
    mkdir(path.join(target, "src", "model"), { recursive: true }),
    mkdir(path.join(target, "src", "hotfix"), { recursive: true }),
    mkdir(path.join(target, "game_config", "Defines"), { recursive: true }),
    mkdir(path.join(target, "game_config", "Data"), { recursive: true }),
  ]);
  const id = "org.example.large";
  await writeFile(path.join(target, "src", "model", "index.ts"),
    `import { defineGameModule } from "#tiangz/core"; defineGameModule({id: ${JSON.stringify(id)}, version: "1.0.0"});\n`);
  await writeFile(path.join(target, "src", "hotfix", "index.ts"), "export {};\n");
  await writeFile(path.join(target, "tiangz.module.json"), `${JSON.stringify({
    formatVersion: 1,
    id,
    version: "1.0.0",
    engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" },
    dependencies: [],
    capabilities: ["example.large"],
    entries: { model: "src/model/index.ts", hotfix: "src/hotfix/index.ts" },
    gameConfig: {
      project: "game_config/luban.conf",
      target: "server",
      generatedCode: "src/model/generated/config",
      generatedData: "game_config/generated",
      client: { target: "client", generatedCode: "generated/client/code", generatedData: "generated/client/data" },
    },
  }, null, 2)}\n`);
  await writeFile(path.join(target, "game_config", "luban.conf"), `${JSON.stringify({
    groups: [{ names: ["s"], default: true }, { names: ["c"], default: true }],
    schemaFiles: [{ fileName: "Defines", type: "" }],
    dataDir: "Data",
    targets: [
      { name: "server", manager: "Tables", groups: ["s"], topModule: "cfg" },
      { name: "client", manager: "Tables", groups: ["c"], topModule: "cfg" },
    ],
    xargs: [],
  }, null, 2)}\n`);
}

// 写入 count 张两端共有、clientOnly 张只属客户端分组的带中文注释的表，每张一行数据。
// Write count shared and clientOnly client-group commented tables with one row each.
async function writeTables(target, count, clientOnly = 0) {
  let xml = "<module name=\"large\">\n";
  const data = path.join(target, "game_config", "Data");
  await rm(data, { recursive: true, force: true });
  await mkdir(data, { recursive: true });
  for (let bean = 0; bean < count + clientOnly; bean += 1) {
    // 结构与表都要标客户端分组，否则未分组的结构仍会导出到服务端。 / Tag both bean and table, or the bean still reaches the server.
    const group = bean >= count ? " group=\"c\"" : "";
    xml += `  <bean name="Bean${bean}"${group} comment="第${bean}个大配置结构">\n    <var name="id" type="int"/>\n`;
    const row = { id: 1 };
    for (let field = 0; field < fieldsPerBean; field += 1) {
      xml += `    <var name="field_${field}" type="string" comment="字段${field}的中文说明，用于撑大注释块"/>\n`;
      row[`field_${field}`] = "x";
    }
    xml += `  </bean>\n  <table name="TbBean${bean}" value="Bean${bean}" input="*rows@bean${bean}.json"${group} comment="表${bean}"/>\n`;
    await writeFile(path.join(data, `bean${bean}.json`), JSON.stringify({ rows: [row] }));
  }
  await writeFile(path.join(target, "game_config", "Defines", "large.xml"), `${xml}</module>\n`);
}

// 直接运行一次 Luban（官方收录或暂存的插件），返回原始 schema.ts 字节；templateDir 非空时传 --customTemplateDir。
// Run Luban once (vendored official or staged plugin) and return the raw schema.ts bytes.
function runLuban(luban, lubanTarget, templateDir) {
  const code = path.join(temporary, `out-${luban.codeTarget}-${lubanTarget}-${templateDir ? "nocomment" : "official"}`);
  const result = spawnSync(luban.command, [...luban.args, "-t", lubanTarget, "-c", luban.codeTarget,
    ...(templateDir ? ["--customTemplateDir", templateDir] : []),
    "--conf", path.join(moduleRoot, "game_config", "luban.conf"), "-x", `outputCodeDir=${code}`],
  { cwd: moduleRoot, encoding: "utf8", windowsHide: true });
  if (result.error) throw result.error;
  assert.equal(result.status, 0, result.stdout + result.stderr);
  const file = path.join(code, "schema.ts");
  assert.ok(existsSync(file), `Luban wrote no schema.ts for ${lubanTarget}`);
  return readFileSync(file);
}

function runCodegen(mode) {
  const result = spawnSync(process.execPath, [
    "tools/codegen_module_game_config.mjs", "--module-root", moduleRoot, ...(mode ? [mode] : []),
  ], { cwd: root, encoding: "utf8", windowsHide: true });
  if (result.error) throw result.error;
  return { status: result.status, output: `${result.stdout}\n${result.stderr}` };
}

// 用严格模式完整类型检查生成的 schema.ts。 / Fully type-check the generated schema.ts in strict mode.
function assertTypeChecks(file) {
  const program = ts.createProgram([file], {
    noEmit: true,
    strict: true,
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.ESNext,
    skipLibCheck: true,
    types: [],
  });
  const diagnostics = ts.getPreEmitDiagnostics(program);
  assert.equal(diagnostics.length, 0, ts.formatDiagnostics(diagnostics, {
    getCanonicalFileName: (name) => name,
    getCurrentDirectory: () => root,
    getNewLine: () => "\n",
  }));
}
