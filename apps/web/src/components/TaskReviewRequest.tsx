import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { hubGet, hubPost } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";
import "./task-review-request.css";

type Props = {
  sessionId: string; workspaceId: string; taskId: string; projectId: string;
  revision: string; resultId: string; contextVersion: string;
  eligibleState: boolean; hasCurrent: boolean; refresh: () => void;
};
const TASK = "/v1/workspaces/{workspace_id}/tasks/{task_id}" as const;
const REVIEWS = "/v1/workspaces/{workspace_id}/tasks/{task_id}/reviews" as const;
const HUB_REQUEST_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const NO_EFFECT_CODES: Partial<Record<number, readonly string[]>> = {
  400: ["invalid_request", "version_invalid"],
  401: ["authentication_required", "invalid_credential"],
  403: ["permission_denied", "csrf_failed", "origin_rejected"],
  404: ["not_found"],
  409: ["revision_conflict", "stale_fence", "scheduling_held", "context_stale", "invalid_transition"],
  422: ["invalid_reference"],
};
type Marker = "pending" | "confirmed" | null;

async function verify(p: Props, signal: AbortSignal) {
  const workspace = { workspace_id: p.workspaceId };
  const path = { ...workspace, task_id: p.taskId };
  const init = { signal, cache: "no-store" as const };
  const [session, role, projects, task, context, result, reviews] = await Promise.all([
    hubGet("/v1/auth/session", init),
    hubGet("/v1/workspaces/{workspace_id}", { ...init, params: { path: workspace } }),
    hubGet("/v1/workspaces/{workspace_id}/projects", { ...init, params: { path: workspace, query: { limit: 100 } } }),
    hubGet(TASK, { ...init, params: { path } }),
    hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}/context", { ...init, params: { path } }),
    hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}/results/{result_id}", { ...init, params: { path: { ...path, result_id: p.resultId } } }),
    hubGet(REVIEWS, { ...init, params: { path } }),
  ]);
  return session.web_session_id === p.sessionId && role.workspace_id === p.workspaceId
    && ["owner", "admin"].includes(role.role)
    && projects.items?.some((row: {project_id: string; visibility: string}) => row.project_id === p.projectId && row.visibility === "workspace")
    && task.task_id === p.taskId && task.project_id === p.projectId && task.revision === p.revision
    && !task.hold && ["working", "review"].includes(task.status) && task.result_id === p.resultId
    && result.task_id === p.taskId && result.result_id === p.resultId
    && context.task_id === p.taskId && context.task_revision === p.revision && context.context_version === p.contextVersion
    && Array.isArray(reviews.items) && !reviews.next_cursor && !reviews.items.some((row: {validity: string}) => row.validity === "current");
}

export function TaskReviewRequest(p: Props) {
  const client = useQueryClient();
  const key = ["review-request-intent", p.sessionId, p.workspaceId, p.taskId, p.resultId];
  // A tab reload must not turn an uncertain write into a fresh intent.
  // Keep only the opaque operation UUID, not the task contents or request body.
  const storageKey = JSON.stringify(key);
  const { data: marker } = useQuery<Marker>({
    queryKey: key, queryFn: () => null, enabled: false, gcTime: Infinity,
    initialData: () => {
      try { return sessionStorage.getItem(storageKey) ? "pending" : null; }
      catch { return "pending"; }
    },
  });
  const [online, setOnline] = useState(navigator.onLine);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const current = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => { current.current?.abort(); current.current = null; }, []);
  useEffect(() => {
    const disconnect = () => { current.current?.abort(); current.current = null; setBusy(false); setOnline(false); };
    const connect = () => setOnline(true);
    window.addEventListener("offline", disconnect);
    window.addEventListener("online", connect);
    return () => { window.removeEventListener("offline", disconnect); window.removeEventListener("online", connect); };
  }, []);
  const basic = online && p.eligibleState && !p.hasCurrent && Boolean(p.contextVersion);
  const ready = useQuery({
    queryKey: ["review-request-ready", ...key, p.projectId, p.revision, p.contextVersion],
    enabled: basic && !marker, retry: false, refetchOnMount: "always",
    queryFn: ({signal}) => verify(p, signal),
  });
  async function request() {
    if (!basic || !ready.data || ready.error || current.current || client.getQueryData(key)) return;
    const c = new AbortController();
    current.current = c;
    setBusy(true); setMessage("");
    let issued = false;
    try {
      if (!(await verify(p, c.signal)) || c.signal.aborted || !navigator.onLine) {
        if (!c.signal.aborted) { setMessage("The task or your access changed. Check the current review status."); p.refresh(); }
        return;
      }
      const idempotencyKey = crypto.randomUUID();
      sessionStorage.setItem(storageKey, idempotencyKey);
      client.setQueryData(key, "pending"); issued = true;
      await hubPost(REVIEWS, { params: {path: {workspace_id: p.workspaceId, task_id: p.taskId}},
        body: {expected_revision: p.revision, result_id: p.resultId, context_version: p.contextVersion},
        idempotencyKey, signal: c.signal });
      if (!c.signal.aborted) { client.setQueryData(key, "confirmed"); p.refresh(); }
    } catch (error) {
      if (c.signal.aborted) return;
      // An HTTP status alone does not prove that an intermediary response
      // came from Hub or that the write had no effect.
      if (issued && error instanceof HubRequestError && error.code
          && HUB_REQUEST_UUID.test(error.requestId ?? "")
          && NO_EFFECT_CODES[error.status]?.includes(error.code)) {
        try {
          sessionStorage.removeItem(storageKey);
          client.setQueryData(key, null);
        } catch { /* Keep the intent blocked when storage is unavailable. */ }
        setMessage("Hub declined the request. Check current access and task state.");
      } else if (!issued) setMessage("Could not verify the current task and access. No request was sent.");
      p.refresh();
    } finally {
      if (current.current === c) { current.current = null; setBusy(false); }
    }
  }
  async function checkStatus() {
    p.refresh();
    if (marker !== "pending" || current.current || !navigator.onLine) return;
    const c = new AbortController();
    current.current = c;
    setBusy(true);
    const path = { workspace_id: p.workspaceId, task_id: p.taskId };
    const init = { signal: c.signal, cache: "no-store" as const };
    try {
      const operationId = sessionStorage.getItem(storageKey);
      if (!operationId) return;
      const session = await hubGet("/v1/auth/session", init);
      if (session.web_session_id !== p.sessionId || c.signal.aborted) return;
      const [operation, reviews] = await Promise.all([
        hubGet("/v1/workspaces/{workspace_id}/operations/{operation_id}", {
          ...init, params: { path: { workspace_id: p.workspaceId, operation_id: operationId } },
        }),
        hubGet(REVIEWS, { ...init, params: { path } }),
      ]);
      if (!c.signal.aborted && operation.operation_id === operationId &&
          operation.operation_type === "requestTaskReview" && operation.status === "committed" &&
          operation.target?.kind === "review" && reviews.items?.some(
            (row: {review_id: string; result_id: string}) =>
              row.review_id === operation.target.id && row.result_id === p.resultId)) {
        client.setQueryData(key, "confirmed");
      }
    } catch {
      // A missing receipt or an unavailable read is not evidence of no effect.
    } finally {
      if (current.current === c) { current.current = null; setBusy(false); }
    }
  }
  return <div className="aw-request-review">
    <button type="button" disabled={!basic || !ready.data || !!ready.error || ready.isFetching || busy || !!marker} onClick={() => void request()}>Request review</button>
    <p role="status">{message || (p.hasCurrent ? "A current review is recorded." : marker === "pending"
      ? "Review request outcome is not confirmed. Check current status; do not resend."
      : marker === "confirmed" ? "Hub accepted the request. See the current review list."
      : !online ? "Review requests are unavailable offline."
      : busy || ready.isFetching ? "Checking the current task and access…"
      : !ready.data || ready.error || !basic ? "Review requests require verified coordinator access and a reviewable current result." : "Request a review of the current published result.")}</p>
    {marker || message ? <button type="button" disabled={!online || busy} onClick={() => void checkStatus()}>Check current review status</button> : null}
  </div>;
}
