import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { readProbe } from "./src/api.ts";

test("generated OpenAPI client reads the Axum response over loopback", async () => {
  const cwd = fileURLToPath(new URL("../rust/", import.meta.url));
  const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
    cwd,
    encoding: "utf8",
  }));
  const executable = `aw-stack-spike${process.platform === "win32" ? ".exe" : ""}`;
  const child = spawn(join(metadata.target_directory, "debug", executable), ["serve"], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  const closed = once(child, "close");
  const stdout = createInterface({ input: child.stdout });
  try {
    const [origin] = await Promise.race([
      once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
      closed.then(([code]) => { throw new Error(`Probe exited with code ${code}`); }),
    ]);
    assert.deepEqual(await readProbe(origin, AbortSignal.timeout(10_000)), { ready: true });
    await assert.rejects(readProbe(`${origin}/missing`, AbortSignal.timeout(10_000)), /HTTP 404/);
  } finally {
    stdout.close();
    child.kill();
    await closed;
  }
});
