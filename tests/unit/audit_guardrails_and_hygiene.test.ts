import { readFile } from "node:fs/promises";
import path from "node:path";
import ts from "typescript";
import { describe, expect, test } from "vitest";
import { captureHostLogs } from "./helpers/capture_host_logs";

const root = path.resolve(import.meta.dirname, "..", "..");

describe("Batch 4 Guardrails and Post-Audit Hygiene (G-01..G-03, R-P1-7, F-14..F-16)", () => {
  test("G-01: tsconfig.json enforces strict TypeScript isolation and control-flow flags", async () => {
    const raw = JSON.parse(await readFile(path.join(root, "tsconfig.json"), "utf8")) as {
      compilerOptions?: Record<string, unknown>;
    };
    expect(raw.compilerOptions).toMatchObject({
      strict: true,
      isolatedModules: true,
      noImplicitOverride: true,
      noFallthroughCasesInSwitch: true,
      noImplicitReturns: true,
    });
  });

  test("G-02: shared Hotfix class rule rejects all ES #private members on behavior classes while allowing plain helper classes", async () => {
    const rulesUrl = new URL("../../tools/hotfix_class_rules.mjs", import.meta.url);
    const { hotfixClassDiagnostics } = (await import(rulesUrl.href)) as {
      hotfixClassDiagnostics: (
        tree: ts.SourceFile,
        checker: ts.TypeChecker,
      ) => Array<{ code: string; line: number; message: string }>;
    };

    const fixture = path.join(root, "tools", "fixtures", "hotfix-private-identifier.fixture.ts");
    const configFile = ts.readConfigFile(path.join(root, "tsconfig.json"), ts.sys.readFile);
    expect(configFile.error).toBeUndefined();
    const parsed = ts.parseJsonConfigFileContent(configFile.config, ts.sys, root);
    const program = ts.createProgram([...new Set([...parsed.fileNames, fixture])], parsed.options);
    const source = program.getSourceFile(fixture);
    expect(source).toBeDefined();

    const diagnostics = hotfixClassDiagnostics(source!, program.getTypeChecker());
    const privateDiagnostics = diagnostics.filter(
      (item) => item.code === "tiangz.hotfix.private-identifier",
    );
    // PrivateHotfixSystem (#helper, get/set #computed), PrivateRpcHandler (#helper), PrivateExtensionHandler (get #tag)
    expect(privateDiagnostics.map((item) => item.line)).toEqual([11, 12, 13, 25, 33]);
    // #state (line 9) and static #staticHelper (line 10) are caught by shared member rules without duplicate location reporting
    expect(diagnostics.map((item) => item.line)).toEqual([9, 10, 11, 12, 13, 25, 33]);
  });

  test("G-03 / R-P1-7: Cargo.toml denies undocumented unsafe code and removes unused direct rustc-hash dependency", async () => {
    const cargoToml = await readFile(path.join(root, "Cargo.toml"), "utf8");
    const cargoLock = await readFile(path.join(root, "Cargo.lock"), "utf8");
    const rootPkgMatch = cargoLock.match(/\[\[package\]\]\r?\nname = "TiangZ"[\s\S]*?\r?\n\]/);

    expect(cargoToml).toMatch(/\[lints\.rust\][\s\S]*unsafe_code\s*=\s*"deny"/);
    expect(cargoToml).toMatch(/\[lints\.rust\][\s\S]*unsafe_op_in_unsafe_fn\s*=\s*"deny"/);
    expect(cargoToml).toMatch(/\[lints\.clippy\][\s\S]*undocumented_unsafe_blocks\s*=\s*"deny"/);
    expect(cargoToml).toMatch(/\[lints\.clippy\][\s\S]*missing_safety_doc\s*=\s*"deny"/);
    expect(cargoToml).not.toContain("rustc-hash");
    expect(rootPkgMatch?.[0]).toBeDefined();
    expect(rootPkgMatch?.[0]).not.toContain("rustc-hash");
  });

  test("F-14: navmesh_shim includes <exception> without unused <limits>, proto_reader simplifies 10th-byte overflow check, and captureHostLogs restores cleanly", async () => {
    const navmeshShim = await readFile(path.join(root, "src", "native", "navmesh_shim.cpp"), "utf8");
    const protoReader = await readFile(path.join(root, "client_sdk", "godot", "proto_reader.gd"), "utf8");

    expect(navmeshShim).toContain("#include <exception>");
    expect(navmeshShim).not.toContain("#include <limits>");
    expect(protoReader).toContain("shift == 63 and current > 1");
    expect(protoReader).not.toContain("(current & 0x7e)");

    const capture = captureHostLogs();
    capture.restore();
    expect(capture.logs).toEqual([]);
  });

  test("F-15 / F-16: AI architecture context and manual document 22-byte ActorLocation envelope and kcp_wire Option contract", async () => {
    const contextDoc = await readFile(path.join(root, "docs", "ai", "project-context.md"), "utf8");
    const manualDoc = await readFile(path.join(root, "docs", "ai", "business-development-manual.md"), "utf8");

    expect(contextDoc).toContain("22 字节");
    expect(contextDoc).toContain("1 MiB - 22B");
    expect(contextDoc).toContain("kcp_wire");
    expect(manualDoc).toContain("22 字节");
    expect(manualDoc).toContain("1 MiB - 22B");
    expect(manualDoc).toContain("kcp_wire::read_u32");
    expect(manualDoc).toContain("Option");
  });
});
