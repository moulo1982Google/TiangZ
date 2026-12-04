import path from "node:path";
import ts from "typescript";
import * as developerTools from "@tiangz/developer-tools-core";

const root = path.resolve(import.meta.dirname, "..");
const defaultOptions = { typescript: ts, projectRoot: root, coreRoot: path.join(root, "app/core") };
if (typeof developerTools.hotfixClassDiagnostics !== "function" || typeof developerTools.restrictedHotfixDecoratorKind !== "function") {
  throw new Error("Developer Tools 缺少共享 Hotfix 契约检查；请安装当前联合验证的 @tiangz/developer-tools-core（ruleset >= 2）。");
}

function resolveOptions(customOptions) {
  return customOptions ? { ...defaultOptions, ...customOptions } : defaultOptions;
}

/**
 * 汇总共享库 Hotfix 类成员禁令与宿主 ES 私有成员禁令，并按 1-based 位置去重。
 *
 * Combines shared Hotfix class-member restrictions with the host ES private-identifier
 * check, deduplicated by 1-based line:column location.
 */
export function hotfixClassDiagnostics(tree, typeChecker, customOptions) {
  const options = resolveOptions(customOptions);
  const api = options.typescript;
  const diagnostics = developerTools.hotfixClassDiagnostics(tree, typeChecker, options).map(item => ({
    code: item.code, severity: item.severity, file: tree.fileName,
    line: item.location.line + 1, column: item.location.character + 1, message: item.message,
  }));
  const reportedLocations = new Set(
    diagnostics.map((item) => `${item.line}:${item.column}`),
  );
  const visit = (node) => {
    if (api.isClassDeclaration(node)) {
      const kind = typeChecker
        ? developerTools.restrictedHotfixDecoratorKind(node, typeChecker, options)
        : undefined;
      if (kind) {
        for (const member of node.members) {
          if (!member.name || !api.isPrivateIdentifier(member.name)) continue;
          const position = tree.getLineAndCharacterOfPosition(member.getStart(tree));
          const line = position.line + 1;
          const column = position.character + 1;
          if (reportedLocations.has(`${line}:${column}`)) continue;
          reportedLocations.add(`${line}:${column}`);
          diagnostics.push({
            code: "tiangz.hotfix.private-identifier",
            severity: "error",
            file: tree.fileName,
            line,
            column,
            message: `${kind}类不能声明 ES 私有成员 ${member.name.text}；Hotfix 仅复制 prototype 描述符，私有品牌槽在目标 Model 实例上无法通过 V8 品牌校验。 / Behavior classes must not declare ES private member ${member.name.text}; Hotfix copies prototype descriptors without private brand slots.`,
          });
        }
      }
    }
    api.forEachChild(node, visit);
  };
  visit(tree);
  return diagnostics;
}

export function restrictedDecoratorKind(node, typeChecker, customOptions) {
  return developerTools.restrictedHotfixDecoratorKind(node, typeChecker, resolveOptions(customOptions));
}
