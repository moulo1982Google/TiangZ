import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const excludedDirs = new Set(["node_modules", "target", ".git", "dist", "temp", ".build-tmp"]);
const defaultDisplayLimit = 20;

const forbiddenSiblingPattern =
  /(?:^|[/\\])(?:\.\.[/\\])*(?:TiangZ-0\.7|TiangZ-DBProxy-0\.7)(?:[/\\]|$)/i;

const args = new Set(process.argv.slice(2));
const verbose = args.has("--verbose");
const jsonOutput = args.has("--json");

const mdFiles = collectMarkdownFiles(root);
const issues = [];

for (const filePath of mdFiles) {
  scanMarkdownFile(filePath, issues);
}

if (jsonOutput) {
  console.log(
    JSON.stringify(
      {
        scannedFiles: mdFiles.length,
        issueCount: issues.length,
        issues,
      },
      null,
      2,
    ),
  );
  if (issues.length > 0) process.exit(1);
  process.exit(0);
}

if (issues.length > 0) {
  console.error(
    `文档链接检查失败 / Document link verification failed (${issues.length} issue(s) across ${mdFiles.length} markdown files):`,
  );
  const shown = verbose ? issues : issues.slice(0, defaultDisplayLimit);
  for (const item of shown) {
    console.error(`- ${item.file}:${item.line} [${item.reason}] ${item.target}`);
  }
  if (!verbose && issues.length > defaultDisplayLimit) {
    console.error(
      `... omitted ${issues.length - defaultDisplayLimit} more issue(s); re-run with --verbose for the full list.`,
    );
  }
  process.exit(1);
}

console.log(`文档链接检查通过：已检查 ${mdFiles.length} 个 Markdown 文件，0 个失效或非法链接。`);

/**
 * 递归收集仓库内全部 Markdown 文件（排除 node_modules、target、.git）。
 *
 * Recursively collects all Markdown files in the repository, excluding
 * node_modules, target, and .git directories.
 */
function collectMarkdownFiles(directory) {
  const results = [];
  const stack = [directory];
  while (stack.length > 0) {
    const current = stack.pop();
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      if (entry.isDirectory()) {
        if (excludedDirs.has(entry.name)) continue;
        stack.push(path.join(current, entry.name));
      } else if (entry.isFile() && entry.name.toLowerCase().endsWith(".md")) {
        results.push(path.join(current, entry.name));
      }
    }
  }
  results.sort();
  return results;
}

/**
 * 逐行扫描单个 Markdown 文件的 inline 链接与 reference 定义，跳过围栏代码块与行内代码。
 *
 * Scans inline links and reference definitions in a Markdown file while
 * skipping fenced code blocks and inline code spans.
 */
function scanMarkdownFile(filePath, results) {
  const content = readFileSync(filePath, "utf8");
  const lines = content.split(/\r?\n/);
  let inFence = false;
  let fenceChar = "";
  let fenceLen = 0;

  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    const fenceMatch = line.match(/^\s{0,3}(`{3,}|~{3,})/);
    if (fenceMatch) {
      const marker = fenceMatch[1];
      if (!inFence) {
        inFence = true;
        fenceChar = marker[0];
        fenceLen = marker.length;
        continue;
      }
      const closing = new RegExp(`^\\s{0,3}${fenceChar}{${fenceLen},}\\s*$`);
      if (closing.test(line)) {
        inFence = false;
        continue;
      }
    }
    if (inFence) continue;

    const lineNumber = index + 1;
    const masked = maskInlineCodeSpans(line);

    const refMatch = masked.match(/^\s{0,3}\[[^\]]+\]:\s*(?:<([^>\r\n]+)>|([^\s]+))/);
    if (refMatch) {
      const rawTarget = (refMatch[1] ?? refMatch[2] ?? "").trim();
      validateTarget(filePath, lineNumber, rawTarget, results);
      continue;
    }

    for (const rawTarget of extractInlineLinkTargets(masked)) {
      validateTarget(filePath, lineNumber, rawTarget, results);
    }
  }
}

/**
 * 将行内反引号代码片段替换为空格，避免把代码示例中的 `[a](b)` 误判为 Markdown 链接。
 *
 * Replaces inline backtick code spans with spaces so code examples such as
 * `[a](b)` are not misidentified as Markdown links.
 */
function maskInlineCodeSpans(line) {
  let out = "";
  let i = 0;
  while (i < line.length) {
    if (line[i] === "\\") {
      out += line.slice(i, i + 2);
      i += 2;
      continue;
    }
    if (line[i] === "`") {
      let tickCount = 1;
      while (i + tickCount < line.length && line[i + tickCount] === "`") {
        tickCount += 1;
      }
      const delim = "`".repeat(tickCount);
      const closeIndex = line.indexOf(delim, i + tickCount);
      if (closeIndex !== -1) {
        out += " ".repeat(closeIndex + tickCount - i);
        i = closeIndex + tickCount;
        continue;
      }
      out += delim;
      i += tickCount;
      continue;
    }
    out += line[i];
    i += 1;
  }
  return out;
}

/**
 * 提取单行内的 Markdown inline 链接目标，支持嵌套方括号与目标中的配对圆括号。
 *
 * Extracts Markdown inline link targets on a single line, supporting nested
 * square brackets and balanced parentheses inside targets.
 */
function extractInlineLinkTargets(line) {
  const targets = [];
  let i = 0;
  while (i < line.length) {
    if (line[i] === "\\") {
      i += 2;
      continue;
    }
    if (line[i] !== "[") {
      i += 1;
      continue;
    }
    let depth = 1;
    let j = i + 1;
    while (j < line.length && depth > 0) {
      if (line[j] === "\\") {
        j += 2;
        continue;
      }
      if (line[j] === "[") depth += 1;
      else if (line[j] === "]") depth -= 1;
      j += 1;
    }
    if (depth !== 0) {
      i += 1;
      continue;
    }
    if (j >= line.length || line[j] !== "(") {
      i += 1;
      continue;
    }
    let k = j + 1;
    while (k < line.length && /\s/.test(line[k])) k += 1;
    if (k >= line.length) break;

    let rawTarget = "";
    if (line[k] === "<") {
      const endAngle = line.indexOf(">", k + 1);
      if (endAngle === -1) {
        i = j + 1;
        continue;
      }
      rawTarget = line.slice(k + 1, endAngle);
      const closeParen = line.indexOf(")", endAngle + 1);
      i = closeParen === -1 ? endAngle + 1 : closeParen + 1;
    } else {
      let parenDepth = 0;
      const start = k;
      while (k < line.length) {
        const ch = line[k];
        if (ch === "\\") {
          k += 2;
          continue;
        }
        if (ch === "(") {
          parenDepth += 1;
          k += 1;
          continue;
        }
        if (ch === ")") {
          if (parenDepth === 0) break;
          parenDepth -= 1;
          k += 1;
          continue;
        }
        if (/\s/.test(ch) && parenDepth === 0) break;
        k += 1;
      }
      rawTarget = line.slice(start, k);
      let closeParen = k;
      while (closeParen < line.length && line[closeParen] !== ")") {
        if (line[closeParen] === "\\") closeParen += 2;
        else closeParen += 1;
      }
      i = closeParen < line.length ? closeParen + 1 : k;
    }

    if (rawTarget) targets.push(rawTarget.trim());
  }
  return targets;
}

/**
 * 校验单个链接目标：忽略外部 URL 与纯锚点，拒绝本机兄弟仓路径、越界路径与不存在的本地目标。
 *
 * Validates a single link target: ignores external URLs and pure anchors, and
 * rejects local sibling repo paths, out-of-repo escapes, and missing local targets.
 */
function validateTarget(filePath, lineNumber, rawTarget, results) {
  if (!rawTarget || rawTarget.startsWith("#")) return;
  if (/^(?:https?:|mailto:|tel:|data:|javascript:|vscode:|file:)/i.test(rawTarget)) {
    return;
  }

  const relativeFile = path.relative(root, filePath).replaceAll("\\", "/");
  const stripped = rawTarget.split("#")[0].split("?")[0].trim();
  if (!stripped) return;

  let decoded = stripped;
  try {
    decoded = decodeURIComponent(stripped);
  } catch {
    results.push({
      file: relativeFile,
      line: lineNumber,
      reason: "invalid-uri-encoding",
      target: rawTarget,
    });
    return;
  }

  if (forbiddenSiblingPattern.test(decoded)) {
    results.push({
      file: relativeFile,
      line: lineNumber,
      reason: "forbidden-sibling-path",
      target: rawTarget,
    });
    return;
  }

  const resolved = path.resolve(path.dirname(filePath), decoded);
  const relFromRoot = path.relative(root, resolved);
  if (relFromRoot.startsWith("..") || path.isAbsolute(relFromRoot)) {
    results.push({
      file: relativeFile,
      line: lineNumber,
      reason: "escapes-repository-root",
      target: rawTarget,
    });
    return;
  }

  if (!existsSync(resolved)) {
    results.push({
      file: relativeFile,
      line: lineNumber,
      reason: "missing-target",
      target: rawTarget,
    });
  }
}
