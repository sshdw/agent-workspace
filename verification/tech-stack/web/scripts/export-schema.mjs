import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const rustDirectory = fileURLToPath(new URL("../../rust/", import.meta.url));
const schema = execFileSync("cargo", ["run", "--quiet", "--locked", "--", "schema"], {
  cwd: rustDirectory,
  stdio: ["ignore", "pipe", "inherit"],
});
mkdirSync(new URL("../target/", import.meta.url), { recursive: true });
writeFileSync(new URL("../target/openapi.json", import.meta.url), schema);
