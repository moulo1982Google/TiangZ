import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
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

const inGitRepo = isInsideGitWorkTree(root);
const mdFiles = inGitRepo ? collectGitMarkdownFiles(root) : collectMarkdownFiles(root);
const issues = [];
const localTargets = [];

for (const filePath of mdFiles) {
  scanMarkdownFile(filePath, issues, localTargets);
}

if (inGitRepo && localTargets.length > 0) {
  for (const ignored of findGitIgnoredTargets(root, localTargets)) {
    issues.push({
      file: ignored.file,
      line: ignored.line,
      reason: "gitignored-target",
      target: ignored.target,
    });
  }
}

issues.sort(
  (left, right) =>
    left.file.localeCompare(right.file) ||
    left.line - right.line ||
    left.target.localeCompare(right.target),
);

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
 * 检测给定目录是否位于 Git 工作树内。
 *
 * Checks whether the given directory is inside a Git work tree.
 */
function isInsideGitWorkTree(directory) {
  const probe = spawnSync("git", ["rev-parse", "--is-inside-work-tree"], {
    cwd: directory,
    encoding: "utf8",
    windowsHide: true,
  });
  return !probe.error && probe.status === 0 && probe.stdout.trim() === "true";
}

/**
 * 通过 `git ls-files` 收集仓库内已跟踪及未被忽略的 Markdown 文件，自动跳过 `.gitignore` 与 `.git/info/exclude` 匹配项。
 *
 * Collects tracked and non-ignored Markdown files via `git ls-files`, automatically
 * skipping files matched by `.gitignore` or `.git/info/exclude`.
 */
function collectGitMarkdownFiles(directory) {
  const listed = spawnSync(
    "git",
    ["ls-files", "--cached", "--others", "--exclude-standard", "-z"],
    {
      cwd: directory,
      encoding: "utf8",
      windowsHide: true,
      maxBuffer: 32 * 1024 * 1024,
    },
  );
  if (listed.error) throw listed.error;
  if (listed.status !== 0) {
    throw new Error(`git ls-files failed (exit ${listed.status}): ${listed.stderr.trim()}`);
  }
  const results = [];
  for (const rel of listed.stdout.split("\0")) {
    if (!rel || !rel.toLowerCase().endsWith(".md")) continue;
    if (rel.split("/").some((segment) => excludedDirs.has(segment))) continue;
    const absolute = path.resolve(directory, rel);
    if (!existsSync(absolute)) continue;
    results.push(absolute);
  }
  results.sort();
  return results;
}

/**
 * 批量通过 `git check-ignore -z --stdin` 检查本地链接目标是否命中 `.gitignore` 或 `.git/info/exclude`。
 *
 * Batch-checks local link targets via `git check-ignore -z --stdin` to reject links
 * pointing to paths matched by `.gitignore` or `.git/info/exclude` (excluding tracked files).
 */
function findGitIgnoredTargets(directory, targets) {
  const querySet = new Set();
  for (const item of targets) {
    querySet.add(item.relFromRoot);
    if (item.isDirectory) querySet.add(`${item.relFromRoot}/`);
  }
  if (querySet.size === 0) return [];
  const check = spawnSync("git", ["check-ignore", "-z", "--stdin"], {
    cwd: directory,
    input: `${[...querySet].join("\0")}\0`,
    encoding: "utf8",
    windowsHide: true,
    maxBuffer: 32 * 1024 * 1024,
  });
  if (check.error) throw check.error;
  if (check.status !== 0 && check.status !== 1) {
    throw new Error(`git check-ignore failed (exit ${check.status}): ${check.stderr.trim()}`);
  }
  const ignoredSet = new Set(
    check.status === 0 ? check.stdout.split("\0").filter(Boolean) : [],
  );
  if (ignoredSet.size === 0) return [];
  return targets.filter(
    (item) =>
      ignoredSet.has(item.relFromRoot) ||
      (item.isDirectory && ignoredSet.has(`${item.relFromRoot}/`)),
  );
}

/**
 * 递归收集仓库内全部 Markdown 文件（排除 node_modules、target、.git）；仅在非 Git 目录下回退使用。
 *
 * Recursively collects all Markdown files in the repository, excluding
 * node_modules, target, and .git directories; used as a fallback outside Git work trees.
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
function scanMarkdownFile(filePath, results, localTargets) {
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
      validateTarget(filePath, lineNumber, rawTarget, results, localTargets);
      continue;
    }

    for (const rawTarget of extractInlineLinkTargets(masked)) {
      validateTarget(filePath, lineNumber, rawTarget, results, localTargets);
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
 * 校验单个链接目标：忽略外部 URL 与纯锚点，拒绝本机兄弟仓路径、越界路径与不存在的本地目标，
 * 并收集已存在的仓内目标供后续批量检测 `.gitignore`/`.git/info/exclude`。
 *
 * Validates a single link target: ignores external URLs and pure anchors, rejects
 * local sibling repo paths, out-of-repo escapes, and missing local targets, and
 * records existing in-repo targets for batch `.gitignore`/`.git/info/exclude` checks.
 */
function validateTarget(filePath, lineNumber, rawTarget, results, localTargets) {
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
    return;
  }

  const normalizedRel = relFromRoot.replaceAll("\\", "/");
  if (normalizedRel && normalizedRel !== ".") {
    localTargets.push({
      file: relativeFile,
      line: lineNumber,
      target: rawTarget,
      relFromRoot: normalizedRel,
      isDirectory: statSync(resolved).isDirectory(),
    });
  }
}
