import "./task-recovery-panel.css";
import { useCallback, useEffect, useRef, useState } from "react";
import { hubGet } from "../api/client.ts";

type Summary = { recovery_id: string; status: string; completeness: string; cause: string; missing: string[] };
type Page = { items: Summary[]; next_cursor: string | null };

export function TaskRecoveryPanel({ workspaceId, taskId }: { workspaceId: string; taskId: string }) {
  const active = useRef<AbortController | null>(null);
  const [page, setPage] = useState<Page | null>(null);
  const [state, setState] = useState<"idle" | "loading" | "ready" | "error">("idle");
  useEffect(() => {
    function clear() {
      active.current?.abort();
      active.current = null;
      setPage(null);
      setState("idle");
    }
    function visibility() { if (document.visibilityState === "hidden") clear(); }
    window.addEventListener("pagehide", clear);
    window.addEventListener("offline", clear);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      active.current?.abort();
      window.removeEventListener("pagehide", clear);
      window.removeEventListener("offline", clear);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [workspaceId, taskId]);
  const cursorRead = useRef<string | undefined>(undefined);
  const load = useCallback(async (cursor?: string) => {
    if (active.current && !active.current.signal.aborted) return;
    cursorRead.current = cursor;
    const controller = new AbortController();
    active.current = controller;
    setState("loading");
    setPage(null);
    try {
      const result: Page = await hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery", {
        params: { path: { workspace_id: workspaceId, task_id: taskId }, query: cursor ? { page_cursor: cursor } : {} },
        signal: controller.signal, cache: "no-store",
      });
      if (controller.signal.aborted) return;
      if (!Array.isArray(result.items)) throw new Error("Invalid recovery page");
      setPage(result);
      setState("ready");
    } catch {
      if (!controller.signal.aborted) setState("error");
    } finally {
      if (active.current === controller) active.current = null;
    }
  }, [workspaceId, taskId]);
  useEffect(() => {
    if (state !== "ready") return;
    const check = window.setTimeout(() => void load(cursorRead.current), 30_000);
    return () => window.clearTimeout(check);
  }, [load, state]);
  return <section className="aw-task-recovery" aria-label="Recovery packages">
    <h2>Recovery packages</h2>
    <button type="button" aria-disabled={state === "loading"} onClick={() => void load()}>
      {state === "idle" ? "View recovery summaries" : "Refresh recovery summaries"}
    </button>
    {state === "loading" && <p role="status">Checking recovery access…</p>}
    {state === "error" && <p role="alert">Recovery summaries are unavailable.</p>}
    {page && <>
      {page.items.length === 0 && <p>No recovery packages are visible for this task.</p>}
      <ul>{page.items.map(item => <li key={item.recovery_id}>
        <p>Package status: {item.status}</p><p>Evidence completeness: {item.completeness}</p>
        <p>Loss cause: {item.cause}</p>
        {item.missing.length > 0 && <ul>{item.missing.map((gap, i) => <li key={i}>{gap}</li>)}</ul>}
      </li>)}</ul>
      {page.next_cursor && <button type="button" onClick={() => void load(page.next_cursor!)}>Next recovery page</button>}
      <p>Summary only. Detailed evidence and recovery management are not available here.</p>
    </>}
  </section>;
}
