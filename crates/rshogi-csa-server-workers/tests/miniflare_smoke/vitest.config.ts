import { defineConfig } from "vitest/config";
import { fileURLToPath } from "node:url";
import { dirname } from "node:path";

const here = dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  test: {
    dir: here,
    globalSetup: [`${here}/global-setup.ts`],
    include: ["*.test.ts"],
    testTimeout: 30_000,
    hookTimeout: 30_000,
    // 各ファイルは固有の port と一時 directory で Miniflare を起動するので並列に走らせられる。
    // 所要時間の大半は alarm や close の実時間待ちで CPU を使わないため、core 数より多くする。
    maxWorkers: 6,
    pool: "forks",
  },
});
