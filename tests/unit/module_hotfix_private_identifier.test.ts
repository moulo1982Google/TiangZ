import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { describe, expect, test } from "vitest";

interface ModuleDiagnostic {
  code: string;
  severity?: string;
  file?: string;
  line?: number;
  column?: number;
  message: string;
}

interface ModuleCompilerOptions {
  project: string;
  moduleId: string;
  root: string;
  catalog: unknown;
  modulesOnly: boolean;
  json?: boolean;
  contractWarnings?: ModuleDiagnostic[];
}

const repoRoot = path.resolve(import.meta.dirname, "..", "..");

async function loadModuleTools(): Promise<{
  loadGameModuleCatalog: (options: {
    projectRoot: string;
    modulesDirectory: string;
  }) => Promise<unknown>;
  runModuleCompiler: (options: ModuleCompilerOptions) => void;
}> {
  const catalogUrl = pathToFileURL(path.join(repoRoot, "tools", "game_module_catalog.mjs")).href;
  const typecheckUrl = pathToFileURL(path.join(repoRoot, "tools", "module_typecheck.mjs")).href;
  const [{ loadGameModuleCatalog }, { runModuleCompiler }] = await Promise.all([
    import(catalogUrl) as Promise<{
      loadGameModuleCatalog: (options: {
        projectRoot: string;
        modulesDirectory: string;
      }) => Promise<unknown>;
    }>,
    import(typecheckUrl) as Promise<{
      runModuleCompiler: (options: ModuleCompilerOptions) => void;
    }>,
  ]);
  return { loadGameModuleCatalog, runModuleCompiler };
}

async function createTempModule(hotfixSource: string): Promise<{
  modulesDir: string;
  moduleDir: string;
  projectFile: string;
}> {
  const modulesDir = await mkdtemp(path.join(os.tmpdir(), "tiangz-hotfix-private-"));
  const moduleDir = path.join(modulesDir, "private-check");
  await mkdir(path.join(moduleDir, "src", "model"), { recursive: true });
  await mkdir(path.join(moduleDir, "src", "hotfix"), { recursive: true });

  const corePublic = path.join(repoRoot, "app", "core", "public.ts").replaceAll("\\", "/");
  const modelPublic = path.join(repoRoot, "app", "model", "public.ts").replaceAll("\\", "/");

  await writeFile(
    path.join(moduleDir, "tiangz.module.json"),
    JSON.stringify(
      {
        formatVersion: 1,
        id: "org.tiangz.test.private-hotfix",
        version: "1.0.0",
        description: "Temporary external module testing Hotfix ES #private member rejection.",
        engine: { minVersion: "0.7.0", maxVersionExclusive: "0.8.0" },
        dependencies: [],
        capabilities: ["test.private-hotfix"],
        entries: {
          model: "src/model/index.ts",
          hotfix: "src/hotfix/index.ts",
        },
      },
      null,
      2,
    ),
  );

  await writeFile(
    path.join(moduleDir, "tsconfig.json"),
    JSON.stringify(
      {
        compilerOptions: {
          target: "ES2022",
          module: "ES2022",
          moduleResolution: "Bundler",
          strict: true,
          experimentalDecorators: true,
          useDefineForClassFields: true,
          skipLibCheck: true,
          paths: {
            "#tiangz/core": [corePublic],
            "#tiangz/model": [modelPublic],
            "#tiangz/module": ["./src/model/index.ts"],
          },
        },
        include: ["src/**/*.ts"],
      },
      null,
      2,
    ),
  );

  await writeFile(
    path.join(moduleDir, "src", "model", "index.ts"),
    [
      'import { Component, component, defineGameModule } from "#tiangz/core";',
      "",
      "@component()",
      "export class PrivateCheckComponent extends Component {",
      "  protected count = 0;",
      "}",
      "",
      "export interface PrivateCheckComponent {",
      "  Step(): number;",
      "}",
      "",
      "defineGameModule({",
      '  id: "org.tiangz.test.private-hotfix",',
      '  version: "1.0.0",',
      "  modelExports: { PrivateCheckComponent },",
      "  requiredSystems: [PrivateCheckComponent],",
      "});",
      "",
    ].join("\n"),
  );

  await writeFile(path.join(moduleDir, "src", "hotfix", "index.ts"), hotfixSource);

  return {
    modulesDir,
    moduleDir,
    projectFile: path.join(moduleDir, "tsconfig.json"),
  };
}

describe("F-11 module typecheck Hotfix ES #private member rejection", () => {
  test("F-11: runModuleCompiler rejects @hotfixFor #helper() and private accessors without duplicating instance-state errors", async () => {
    const { loadGameModuleCatalog, runModuleCompiler } = await loadModuleTools();
    const { modulesDir, projectFile } = await createTempModule(
      [
        'import { hotfixFor } from "#tiangz/model";',
        'import { PrivateCheckComponent } from "#tiangz/module";',
        "",
        "@hotfixFor(PrivateCheckComponent)",
        "class PrivateCheckSystem extends PrivateCheckComponent {",
        "  #state = 0;",
        "  static normalStatic(): number { return 1; }",
        "  #helper(): number { return this.count + this.#state; }",
        "  get #computed(): number { return this.#helper() + PrivateCheckSystem.normalStatic(); }",
        "  set #computed(value: number) { this.count = value; }",
        "  override Step(): number {",
        "    this.#computed = this.#computed + 1;",
        "    return this.count;",
        "  }",
        "}",
        "",
        "void PrivateCheckSystem;",
        "export {};",
        "",
      ].join("\n"),
    );

    try {
      const catalog = await loadGameModuleCatalog({
        projectRoot: repoRoot,
        modulesDirectory: modulesDir,
      });

      let caught: (Error & { diagnostics?: ModuleDiagnostic[] }) | undefined;
      try {
        runModuleCompiler({
          project: projectFile,
          moduleId: "org.tiangz.test.private-hotfix",
          root: repoRoot,
          catalog,
          modulesOnly: true,
          json: true,
        });
      } catch (error) {
        caught = error as Error & { diagnostics?: ModuleDiagnostic[] };
      }

      expect(caught).toBeDefined();
      expect(caught?.message).toContain("runtime contracts failed");
      const diagnostics = caught?.diagnostics ?? [];
      const privateErrors = diagnostics.filter(
        (item) => item.code === "tiangz.hotfix.private-identifier" && item.severity === "error",
      );
      const stateErrors = diagnostics.filter(
        (item) => item.code === "tiangz.hotfix.instance-state" && item.severity === "error",
      );
      expect(privateErrors).toHaveLength(3);
      expect(stateErrors).toHaveLength(2);
      expect(diagnostics).toHaveLength(5);

      const locations = new Set(
        diagnostics.map((item) => `${item.file?.toLowerCase()}:${item.line}:${item.column}`),
      );
      expect(locations.size).toBe(diagnostics.length);
      expect(privateErrors.some((item) => item.message.includes("#helper"))).toBe(true);
      expect(privateErrors.some((item) => item.message.includes("#computed"))).toBe(true);
    } finally {
      await rm(modulesDir, { recursive: true, force: true });
    }
  });

  test("F-11: runModuleCompiler allows #private members on non-Hotfix helper classes inside a module", async () => {
    const { loadGameModuleCatalog, runModuleCompiler } = await loadModuleTools();
    const { modulesDir, projectFile } = await createTempModule(
      [
        'import { hotfixFor } from "#tiangz/model";',
        'import { PrivateCheckComponent } from "#tiangz/module";',
        "",
        "class PlainHelper {",
        "  #offset(): number { return 1; }",
        "  next(base: number): number { return base + this.#offset(); }",
        "}",
        "",
        "@hotfixFor(PrivateCheckComponent)",
        "class CleanCheckSystem extends PrivateCheckComponent {",
        "  override Step(): number {",
        "    this.count = new PlainHelper().next(this.count);",
        "    return this.count;",
        "  }",
        "}",
        "",
        "void CleanCheckSystem;",
        "export {};",
        "",
      ].join("\n"),
    );

    try {
      const catalog = await loadGameModuleCatalog({
        projectRoot: repoRoot,
        modulesDirectory: modulesDir,
      });

      const warnings: ModuleDiagnostic[] = [];
      expect(() =>
        runModuleCompiler({
          project: projectFile,
          moduleId: "org.tiangz.test.private-hotfix",
          root: repoRoot,
          catalog,
          modulesOnly: true,
          json: true,
          contractWarnings: warnings,
        }),
      ).not.toThrow();
      expect(warnings).toEqual([]);
    } finally {
      await rm(modulesDir, { recursive: true, force: true });
    }
  });
});
