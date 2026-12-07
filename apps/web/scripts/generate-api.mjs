import { execFileSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const webRoot = fileURLToPath(new URL("..", import.meta.url));
const repoRoot = fileURLToPath(new URL("../../..", import.meta.url));
const openapi = join(repoRoot, "docs/03-contracts/openapi.yaml");
const outFile = join(webRoot, "src/api/schema.d.ts");
mkdirSync(dirname(outFile), { recursive: true });
execFileSync("npx", ["openapi-typescript", openapi, "-o", outFile], {
  cwd: webRoot,
  stdio: "inherit",
});