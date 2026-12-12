import path from "node:path";
import { defineConfig } from "vitest/config";
import type { OxcOptions } from "vite";

const oxc = {
  decorator: { legacy: true },
  tsconfig: {
    compilerOptions: {
      experimentalDecorators: true,
      useDefineForClassFields: true,
    },
  },
} as OxcOptions & { readonly tsconfig: object };

export default defineConfig({
  root: path.resolve(import.meta.dirname, "../.."),
  oxc,
  test: {
    include: ["tests/runtime/**/*.spec.ts"],
    fileParallelism: false,
    pool: "forks",
    isolate: true,
    testTimeout: 30_000,
    /** 复用磁盘转换缓存，避免每次重跑都让oxc重新转换全部模块并抬高峰值内存。 / Reuses the on-disk transform cache so oxc does not re-transform every module and spike peak memory on each run. */
    fsModuleCache: true,
  },
});
