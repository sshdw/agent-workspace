import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { onlineManager, useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router";
import { hubGet, hubPost } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";
import { QueryState } from "../components/QueryState.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import "./agents.css";

type Agent = {
  agent_id: string; display_name: string; presence: string; work_state: string;
  lifecycle: string; availability: string;
};
type Task = {
  task_id: string; title: string; status: string; revision: string;
  hold: { lease_disposition: string; reason: string } | null;
};
type Page<T> = { items: T[]; next_cursor: string | null };
type Capability = { status: string; permitted: boolean };
type Negotiation = { capabilities: Record<string, Capability>; deployment_incarnation: string };
type Draft = { taskId: string; revision: string; reason: string; key: string };
type Scope = { workspace: string; project: string | null; session: string; incarnation: string };
const processActions = ["lifecycle.pause", "lifecycle.stop", "lifecycle.kill"] as const;
const eligible = (t: Task) => !t.hold && !["done", "failed", "cancelled"].includes(t.status);
const subscribeOnline = (onChange: () => void) => onlineManager.subscribe(onChange);
const isOnline = () => onlineManager.isOnline() && navigator.onLine;
const canHold = (caps: Negotiation["capabilities"] | undefined) =>
  caps?.["tasks.pause"]?.status === "available" && caps["tasks.pause"].permitted === true;

function negotiateControls(scope: Scope, signal?: AbortSignal): Promise<Negotiation> {
  return hubPost("/v1/workspaces/{workspace_id}/negotiate", {
    params: { path: { workspace_id: scope.workspace } },
    body: { client_kind: "api", client_version: "0.1.0", versions: ["1.0"],
      capabilities: [...processActions, "tasks.pause"] },
    signal,
  });
}

export function AgentsScreen() {
  const { workspaceId, projectId, identity, identityError } = useWorkspace();
  if (!workspaceId || !identity || identityError) {
    return <section><h1>Agents and lineage</h1><p role="status">Select a workspace.</p></section>;
  }
  const scope = { workspace: workspaceId, project: projectId, session: identity.web_session_id,
    incarnation: identity.deployment_incarnation };
  return <Directory key={JSON.stringify(scope)} scope={scope} />;
}

function usePage<T>(scope: Scope, resource: "agents" | "tasks") {
  return useInfiniteQuery({
    queryKey: ["agents-directory", resource, scope],
    initialPageParam: null as string | null,
    queryFn: ({ pageParam, signal }): Promise<Page<T>> =>
      hubGet(resource === "agents" ? "/v1/workspaces/{workspace_id}/agents" : "/v1/workspaces/{workspace_id}/tasks", {
        params: { path: { workspace_id: scope.workspace }, query: {
          ...(scope.project ? { project_id: scope.project } : {}),
          ...(pageParam ? { page_cursor: pageParam } : {}),
        } }, signal, cache: "no-store",
      }),
    getNextPageParam: (page) => page.next_cursor ?? undefined,
    gcTime: 0, staleTime: 0, retry: false, refetchInterval: 4000, refetchOnMount: "always",
  });
}

function Directory({ scope }: { scope: Scope }) {
  const agents = usePage<Agent>(scope, "agents");
  const rows = agents.data?.pages.flatMap((page) => page.items) ?? [];
  return (
    <QueryState heading="Agents and lineage" isLoading={agents.isPending} error={agents.error}
      isEmpty={false} emptyMessage="" onRetry={() => void agents.refetch()}>
      <div className="aw-agents">
        {rows.length ? <ul aria-label="Registered agents" className="aw-agent-list">
          {rows.map((a) => <li className="aw-surface" key={a.agent_id}>
            <h2>{a.display_name}</h2>
            <dl><dt>Presence</dt><dd>{a.presence}</dd><dt>Work state</dt><dd>{a.work_state}</dd>
              <dt>Registry lifecycle</dt><dd>{a.lifecycle}</dd><dt>Availability</dt><dd>{a.availability}</dd></dl>
          </li>)}
        </ul> : <p role="status">No agents visible in this scope.</p>}
        {agents.hasNextPage && <button type="button" disabled={agents.isFetchingNextPage}
          onClick={() => void agents.fetchNextPage()}>Load more agents</button>}
        <ProcessOptions scope={scope} />
      </div>
    </QueryState>
  );
}

function ProcessOptions({ scope }: { scope: Scope }) {
  const negotiation = useQuery({
    queryKey: ["agent-workspace-controls", scope], gcTime: 0, staleTime: 0, retry: false,
    refetchInterval: 15000, refetchOnReconnect: "always",
    queryFn: ({ signal }) => negotiateControls(scope, signal),
  });
  const reply = negotiation.data;
  const caps = negotiation.isError || reply?.deployment_incarnation !== scope.incarnation ? undefined : reply.capabilities;
  const unsupported = processActions.every((action) => caps?.[action]?.status === "unsupported");
  const canRequest = canHold(caps);
  return <section className="aw-surface" aria-labelledby="aw-process-heading">
    <h2 id="aw-process-heading">{unsupported ? "Process control unavailable" : "Process control"}</h2>
    {unsupported ? <p>Pausing, stopping or killing an external process is unsupported in this API mode.</p>
      : <p>{negotiation.isPending ? "Checking Hub capabilities…" :
        "No verified process controller or exact process binding is available on this screen."}</p>}
    {negotiation.isError && <button type="button" onClick={() => void negotiation.refetch()}>Retry capability check</button>}
    {canRequest ? <HoldSelector scope={scope} /> : !negotiation.isPending && <p>No scheduling alternative is confirmed for this session.</p>}
  </section>;
}

function HoldSelector({ scope }: { scope: Scope }) {
  const tasks = usePage<Task>(scope, "tasks");
  const [id, setId] = useState("");
  if (tasks.isPending) return <p role="status">Checking tasks in scope…</p>;
  if (tasks.isError) return <p role="status">Could not confirm tasks in scope. <button type="button"
    onClick={() => void tasks.refetch()}>Refresh tasks</button></p>;
  const rows = tasks.data.pages.flatMap((page) => page.items);
  const selected = rows.find((t) => t.task_id === id);
  const choices = rows.filter((t) => eligible(t) || t.task_id === selected?.task_id);
  return <>
    <h3>Task scheduling</h3>
    <p>A scheduling hold blocks new claims. It does not pause or stop an external process.</p>
    {choices.length ? <label>Task to hold
      <select value={selected?.task_id ?? ""} onChange={(e) => setId(e.target.value)}>
        <option value="">Select a task</option>
        {choices.map((t) => <option key={t.task_id} value={t.task_id}>{t.title}</option>)}
      </select></label> : <p>No eligible task in the current results.</p>}
    {tasks.hasNextPage && <button type="button" disabled={tasks.isFetchingNextPage}
      onClick={() => void tasks.fetchNextPage()}>Load more tasks</button>}
    {selected && <HoldForm key={selected.task_id} scope={scope} task={selected} />}
  </>;
}

function HoldForm({ scope, task }: { scope: Scope; task: Task }) {
  const { workspace, session } = scope;
  const cache = useQueryClient();
  const [reason, setReason] = useState("");
  const [draft, setDraft] = useState<Draft | null>(null);
  const [pending, setPending] = useState(false);
  const [followUp, setFollowUp] = useState<"confirm" | "retry" | "reconcile">("confirm");
  const [retryAt, setRetryAt] = useState(0);
  const [denied, setDenied] = useState(false);
  const [notice, setNotice] = useState("");
  const [confirmedRevision, setConfirmedRevision] = useState("");
  const confirmButton = useRef<HTMLButtonElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const attempt = useRef<AbortController | null>(null);
  const online = useSyncExternalStore(subscribeOnline, isOnline);
  useEffect(() => {
    const unsubscribe = onlineManager.subscribe((connected) => { if (!connected) attempt.current?.abort(); });
    return () => { unsubscribe(); attempt.current?.abort(); };
  }, []);
  const taskLink = useRef<HTMLAnchorElement>(null);
  const restoreTrigger = useRef(false);
  useEffect(() => {
    if (followUp === "reconcile") taskLink.current?.focus();
    else if (draft && !retryAt && online) confirmButton.current?.focus();
    else if (restoreTrigger.current) { trigger.current?.focus(); restoreTrigger.current = false; }
  }, [draft, followUp, retryAt, online]);
  useEffect(() => {
    if (!retryAt) return;
    let timer: number | undefined;
    const wait = () => {
      const remaining = retryAt - performance.now();
      if (remaining <= 0) setRetryAt(0);
      else timer = window.setTimeout(wait, Math.min(remaining, 2_147_483_647));
    };
    wait();
    return () => window.clearTimeout(timer);
  }, [retryAt]);
  async function submit(original: Draft) {
    if (!isOnline() || attempt.current || pending || retryAt || followUp === "reconcile") return;
    const controller = new AbortController();
    attempt.current = controller;
    setPending(true); setNotice("");
    let sent = false;
    try {
      // Cached task rows or pre-offline negotiation are not authority for a
      // mutation. Recheck both on an explicit click, never automatically.
      const [current, controls]: [Task, Negotiation] = await Promise.all([
        hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}", {
          params: { path: { workspace_id: workspace, task_id: original.taskId } },
          cache: "no-store", signal: controller.signal,
        }),
        negotiateControls(scope, controller.signal),
      ]);
      if (controller.signal.aborted || !isOnline()) throw new Error("Preflight interrupted");
      if (controls.deployment_incarnation !== scope.incarnation) {
        setFollowUp("reconcile");
        setNotice("The Hub deployment changed. No hold was sent. Check the current task before considering a new hold.");
        return;
      }
      if (!canHold(controls.capabilities) || current.task_id !== original.taskId) {
        throw new HubRequestError(403, undefined, "Hold access unavailable");
      }
      if (followUp === "confirm" && (current.revision !== original.revision || !eligible(current))) {
        setDraft(null);
        setConfirmedRevision(original.revision);
        setNotice("The task changed. No hold was sent. Review the latest task state before confirming again.");
        void cache.invalidateQueries({ queryKey: ["agents-directory", "tasks"] });
        return;
      }
      // A retry can see a new revision if the original already committed.
      // Do not replace its accepted revision or idempotency key.
      sent = true;
      const reply: Task = await hubPost("/v1/workspaces/{workspace_id}/tasks/{task_id}/hold", {
        params: { path: { workspace_id: workspace, task_id: original.taskId } },
        idempotencyKey: original.key,
        body: { expected_revision: original.revision, reason: original.reason, lease_disposition: "retain" },
      });
      if (reply.task_id !== original.taskId || reply.hold?.lease_disposition !== "retain" ||
          reply.hold.reason !== original.reason || typeof reply.revision !== "string" ||
          !/^[1-9][0-9]{0,18}$/.test(reply.revision) || BigInt(reply.revision) <= BigInt(original.revision)) {
        throw new Error("Unconfirmed result");
      }
      setConfirmedRevision(original.revision); setNotice("Scheduling hold confirmed."); setReason("");
      setDraft(null); setFollowUp("confirm");
      await cache.invalidateQueries({ queryKey: ["agents-directory", "tasks"] });
      void cache.invalidateQueries({ queryKey: ["tasks", workspace] });
      void cache.invalidateQueries({ queryKey: ["task-detail", session, workspace, original.taskId] });
    } catch (error) {
      const response = error instanceof HubRequestError ? error : undefined;
      if (!sent && ![401,403,404].includes(response?.status ?? 0)) {
        setNotice(followUp === "retry"
          ? "Could not recheck access. No retry was sent; the original outcome is still unconfirmed."
          : "Could not recheck access. No hold was sent. Reconnect and check again.");
        return;
      }
      const stillPending = response?.status === 409 && response.code === "operation_pending";
      if (response?.status === 410 && response.code === "idempotency_expired") {
        // An expired receipt says nothing about whether the original request
        // committed. Keep the intent, but do not make it retryable.
        setFollowUp("reconcile");
        setNotice("The operation receipt expired. The original outcome is not confirmed. Check the current task before considering a new hold.");
        void cache.invalidateQueries({ queryKey: ["agents-directory", "tasks"] });
      } else if (stillPending || !response || response.status >= 500 || response.status === 429) {
        setFollowUp("retry");
        if (response?.retryAfterSeconds) setRetryAt(performance.now() + response.retryAfterSeconds * 1000);
        setNotice(stillPending ? "This hold request is still pending at the Hub. Retry the same request to confirm the outcome."
          : "Outcome unknown. Retry the same request to confirm with the Hub.");
      } else {
        const lost = [401,403,404].includes(response.status);
        setDenied(lost);
        if (lost) {
          setDraft(null); setReason(""); setFollowUp("confirm");
          setNotice(followUp === "retry" ? "This action is unavailable. The original outcome is not confirmed."
            : "This action is unavailable.");
        } else if (followUp === "retry") {
          setFollowUp("reconcile");
          setNotice("The Hub could not confirm the original outcome. Check the current task before considering a new hold.");
        } else {
          setDraft(null); setNotice("The Hub did not accept this request. Check the current task before trying again.");
        }
        void cache.invalidateQueries({ queryKey: ["agents-directory", "tasks"] });
      }
    } finally {
      controller.abort();
      attempt.current = null;
      setPending(false);
    }
  }
  return <div>
    {notice && <p role="status">{notice}</p>}
    {!online && <p role="status">Offline. Reconnect before submitting or retrying a hold.</p>}
    {draft && followUp === "reconcile" ? <Link className="aw-task-link" ref={taskLink} to={`/tasks/${draft.taskId}`}>Check current task</Link>
    : draft ? <div className="aw-banner aw-banner--caution">
      <p>Hold scheduling for <strong>{task.title}</strong> at revision {draft.revision}?</p>
      <p>Reason: {draft.reason}. Retain the current lease, if present. No process command will be sent.</p>
      <button ref={confirmButton} type="button" disabled={!online || pending || !!retryAt} onClick={() => void submit(draft)}>
        {pending ? "Submitting…" : followUp === "retry" ? "Retry same request" : "Confirm scheduling hold"}</button>
      {retryAt !== 0 && <p>The Hub asked the client to wait before retrying.</p>}
      {followUp === "confirm" && <button type="button" disabled={pending} onClick={() => { restoreTrigger.current = true; setDraft(null); }}>Cancel</button>}
    </div> : !denied && task.revision !== confirmedRevision && eligible(task) ? <form onSubmit={(e) => {
      e.preventDefault(); if (!isOnline() || !reason.trim()) return;
      setNotice(""); setDraft({ taskId: task.task_id, revision: task.revision, reason: reason.trim(), key: crypto.randomUUID() });
    }}>
      <p>Retain the current lease, if present. The Hub checks the selected task's permissions and revision.</p>
      <label>Reason for hold<input required maxLength={1000} value={reason} onChange={(e) => setReason(e.target.value)} /></label>
      <button ref={trigger} type="submit" disabled={!online || !reason.trim()}>Hold scheduling</button>
    </form> : task.hold && !denied ? <p>Task scheduling is held. External process state is not confirmed.</p> : null}
  </div>;
}
