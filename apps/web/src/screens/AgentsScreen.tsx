import { useEffect, useRef, useState } from "react";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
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
type Draft = { taskId: string; revision: string; reason: string; key: string };
type Scope = { workspace: string; project: string | null; session: string; incarnation: string };
const processActions = ["lifecycle.pause", "lifecycle.stop", "lifecycle.kill"] as const;
const eligible = (t: Task) => !t.hold && !["done", "failed", "cancelled"].includes(t.status);

export function AgentsScreen() {
  const { workspaceId, projectId, identity } = useWorkspace();
  if (!workspaceId || !identity) {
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
    refetchInterval: 15000,
    queryFn: async (): Promise<Record<string, Capability>> => {
      const reply = await hubPost("/v1/workspaces/{workspace_id}/negotiate", {
        params: { path: { workspace_id: scope.workspace } },
        body: { client_kind: "api", client_version: "0.1.0", versions: ["1.0"],
          capabilities: [...processActions, "tasks.pause"] },
      });
      return reply.capabilities;
    },
  });
  const caps = negotiation.isError ? undefined : negotiation.data;
  const unsupported = processActions.every((action) => caps?.[action]?.status === "unsupported");
  const canRequest = caps?.["tasks.pause"]?.status === "available" && caps["tasks.pause"].permitted;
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
  const [unknown, setUnknown] = useState(false);
  const [denied, setDenied] = useState(false);
  const [notice, setNotice] = useState("");
  const [confirmedRevision, setConfirmedRevision] = useState("");
  const confirmButton = useRef<HTMLButtonElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const restoreTrigger = useRef(false);
  useEffect(() => {
    if (draft) confirmButton.current?.focus();
    else if (restoreTrigger.current) { trigger.current?.focus(); restoreTrigger.current = false; }
  }, [draft]);
  async function submit(original: Draft) {
    if (pending) return;
    setPending(true); setNotice("");
    try {
      const reply: Task = await hubPost("/v1/workspaces/{workspace_id}/tasks/{task_id}/hold", {
        params: { path: { workspace_id: workspace, task_id: original.taskId } },
        idempotencyKey: original.key,
        body: { expected_revision: original.revision, reason: original.reason, lease_disposition: "retain" },
      });
      if (reply.task_id !== original.taskId || reply.hold?.lease_disposition !== "retain" ||
          reply.hold.reason !== original.reason) throw new Error("Unconfirmed result");
      setConfirmedRevision(original.revision); setNotice("Scheduling hold confirmed."); setReason(""); setDraft(null); setUnknown(false);
      await cache.invalidateQueries({ queryKey: ["agents-directory", "tasks"] });
      void cache.invalidateQueries({ queryKey: ["tasks", workspace] });
      void cache.invalidateQueries({ queryKey: ["task-detail", session, workspace, original.taskId] });
    } catch (error) {
      if (error instanceof HubRequestError && error.status < 500) {
        setDraft(null); setUnknown(false);
        const lost = [401,403,404].includes(error.status);
        setDenied(lost);
        if (lost) setReason("");
        setNotice(lost ? "This action is unavailable." : "The Hub did not accept this request. Check the current task before trying again.");
        void cache.invalidateQueries({ queryKey: ["agents-directory", "tasks"] });
      } else {
        setUnknown(true); setNotice("Outcome unknown. Retry the same request to confirm with the Hub.");
      }
    } finally { setPending(false); }
  }
  return <div>
    {notice && <p role="status">{notice}</p>}
    {draft ? <div className="aw-banner aw-banner--caution">
      <p>Hold scheduling for <strong>{task.title}</strong> at revision {draft.revision}?</p>
      <p>Reason: {draft.reason}. Retain the current lease, if present. No process command will be sent.</p>
      <button ref={confirmButton} type="button" disabled={pending} onClick={() => void submit(draft)}>
        {unknown ? "Retry same request" : "Confirm scheduling hold"}</button>
      {!unknown && <button type="button" disabled={pending} onClick={() => { restoreTrigger.current = true; setDraft(null); }}>Cancel</button>}
    </div> : !denied && task.revision !== confirmedRevision && eligible(task) ? <form onSubmit={(e) => {
      e.preventDefault(); if (!reason.trim()) return;
      setNotice(""); setDraft({ taskId: task.task_id, revision: task.revision, reason: reason.trim(), key: crypto.randomUUID() });
    }}>
      <p>Retain the current lease, if present. The Hub checks the selected task's permissions and revision.</p>
      <label>Reason for hold<input required maxLength={1000} value={reason} onChange={(e) => setReason(e.target.value)} /></label>
      <button ref={trigger} type="submit" disabled={!reason.trim()}>Hold scheduling</button>
    </form> : task.hold && !denied ? <p>Task scheduling is held. External process state is not confirmed.</p> : null}
  </div>;
}
