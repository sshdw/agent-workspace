import { useState } from "react";
import { Link } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { QueryState } from "../components/QueryState.tsx";
import { GitProvenanceLabel, ReviewValidityLabel, UsageAvailabilityLabel } from "../components/StatusLabels.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { usePermissions } from "../hooks/usePermissions.ts";

function wsEnabled(workspaceId: string | null) {
  return Boolean(workspaceId);
}

export function ConflictsScreen() {
  const { workspaceId } = useWorkspace();
  const query = useQuery({
    queryKey: ["conflicts", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/conflicts", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  return (
    <QueryState
      heading="Conflicts and recovery"
      isLoading={Boolean(workspaceId && query.isLoading)}
      error={workspaceId ? query.error : new Error("Select a workspace.")}
      isEmpty={Boolean(query.data && (query.data.items?.length ?? 0) === 0)}
      emptyMessage="No conflicts in scope. Recovery packages open from task detail."
      onRetry={() => void query.refetch()}
    >
      <h2>Conflicts</h2>
      <table className="aw-table">
        <thead>
          <tr>
            <th>ID</th>
            <th>Status</th>
          </tr>
        </thead>
        <tbody>
          {(query.data?.items ?? []).map((c: any) => (
            <tr key={c.conflict_id}>
              <td className="aw-mono">{c.conflict_id}</td>
              <td>{c.state}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <p>Open a task to inspect recovery packages and locks.</p>
    </QueryState>
  );
}

export function ReviewsGitScreen() {
  const { workspaceId } = useWorkspace();
  const { can } = usePermissions();
  const git = useQuery({
    queryKey: ["git-links", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/git/links", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  const externals = useQuery({
    queryKey: ["external-ops", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/git/operations", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });

  return (
    <QueryState
      heading="Reviews and Git"
      isLoading={Boolean(workspaceId && (git.isLoading || externals.isLoading))}
      error={workspaceId ? (git.error ?? externals.error) : new Error("Select a workspace.")}
      isEmpty={Boolean(git.data && (git.data.items?.length ?? 0) === 0)}
      emptyMessage="No Git links in scope. Task reviews load on task detail."
      onRetry={() => {
        void git.refetch();
        void externals.refetch();
      }}
    >
      {can("git.manage") ? <p>Verify controls available for authorized operators.</p> : null}
      <table className="aw-table">
        <thead>
          <tr>
            <th>Kind</th>
            <th>Provenance</th>
            <th>Commit / branch</th>
          </tr>
        </thead>
        <tbody>
          {(git.data?.items ?? []).map((link: any) => (
            <tr key={link.git_link_id}>
              <td>{link.kind}</td>
              <td>
                <GitProvenanceLabel state={link.state} />
              </td>
              <td className="aw-mono">{link.commit ?? link.branch ?? "—"}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <h2>External operations</h2>
      <ul>
        {(externals.data?.items ?? []).map((op: any) => (
          <li key={op.external_operation_id}>
            {op.action} — {op.state}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export function AgentsScreen() {
  const { workspaceId } = useWorkspace();
  const query = useQuery({
    queryKey: ["agents", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/agents", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  return (
    <QueryState
      heading="Agents and lineage"
      isLoading={Boolean(workspaceId && query.isLoading)}
      error={workspaceId ? query.error : new Error("Select a workspace.")}
      isEmpty={Boolean(query.data && (query.data.items?.length ?? 0) === 0)}
      emptyMessage="No agents registered."
      onRetry={() => void query.refetch()}
    >
      <table className="aw-table">
        <thead>
          <tr>
            <th>Name</th>
            <th>Presence</th>
            <th>Work state</th>
          </tr>
        </thead>
        <tbody>
          {(query.data?.items ?? []).map((a: any) => (
            <tr key={a.agent_id}>
              <td>{a.display_name}</td>
              <td>{a.presence}</td>
              <td>{a.work_state}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </QueryState>
  );
}

export function InboxScreen() {
  const { workspaceId } = useWorkspace();
  const inbox = useQuery({
    queryKey: ["inbox", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/inbox", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  const messages = useQuery({
    queryKey: ["messages", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/messages", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  return (
    <QueryState
      heading="Inbox"
      isLoading={Boolean(workspaceId && (inbox.isLoading || messages.isLoading))}
      error={workspaceId ? (inbox.error ?? messages.error) : new Error("Select a workspace.")}
      isEmpty={Boolean(inbox.data && (inbox.data.items?.length ?? 0) === 0)}
      emptyMessage="Inbox is empty."
      onRetry={() => {
        void inbox.refetch();
        void messages.refetch();
      }}
    >
      <ul>
        {(inbox.data?.items ?? []).map((item: any) => (
          <li key={item.inbox_item_id}>
            {item.kind} — delivery {item.delivery_status}, read {item.read_status}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export function KnowledgeScreen() {
  const { workspaceId, projectId } = useWorkspace();
  const query = useQuery({
    queryKey: ["knowledge", workspaceId, projectId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/knowledge", {
        params: {
          path: { workspace_id: workspaceId! },
          query: projectId ? { project_id: projectId } : {},
        },
      }),
  });
  return (
    <QueryState
      heading="Knowledge"
      isLoading={Boolean(workspaceId && query.isLoading)}
      error={workspaceId ? query.error : new Error("Select a workspace.")}
      isEmpty={Boolean(query.data && (query.data.items?.length ?? 0) === 0)}
      emptyMessage="No knowledge records."
      onRetry={() => void query.refetch()}
    >
      <ul>
        {(query.data?.items ?? []).map((k: any) => (
          <li key={k.knowledge_id}>
            {k.title} — {k.status}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export function ArtifactsScreen() {
  const { workspaceId, projectId } = useWorkspace();
  const folders = useQuery({
    queryKey: ["folders", workspaceId, projectId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/folders", {
        params: {
          path: { workspace_id: workspaceId! },
          query: projectId ? { project_id: projectId } : {},
        },
      }),
  });
  const artifacts = useQuery({
    queryKey: ["artifacts", workspaceId, projectId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/artifacts", {
        params: {
          path: { workspace_id: workspaceId! },
          query: projectId ? { project_id: projectId } : {},
        },
      }),
  });
  return (
    <QueryState
      heading="Artifacts"
      isLoading={Boolean(workspaceId && (folders.isLoading || artifacts.isLoading))}
      error={workspaceId ? (folders.error ?? artifacts.error) : new Error("Select a workspace.")}
      isEmpty={Boolean(artifacts.data && (artifacts.data.items?.length ?? 0) === 0)}
      emptyMessage="No artifacts in scope."
      onRetry={() => {
        void folders.refetch();
        void artifacts.refetch();
      }}
    >
      <p>{folders.data?.items?.length ?? 0} folders</p>
      <ul>
        {(artifacts.data?.items ?? []).map((a: any) => (
          <li key={a.artifact_id}>
            {a.name} — {a.status}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

const OQ007_BANNER =
  "Live provider telemetry is blocked on OQ-007. Observations may be unknown, stale, or missing; the UI does not show fabricated healthy quota.";

export function UsageScreen() {
  const { workspaceId } = useWorkspace();
  const pools = useQuery({
    queryKey: ["quota-pools", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/quota/pools", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  const alerts = useQuery({
    queryKey: ["quota-alerts", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/quota/alerts", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  return (
    <QueryState
      heading="Usage"
      isLoading={Boolean(workspaceId && (pools.isLoading || alerts.isLoading))}
      error={workspaceId ? (pools.error ?? alerts.error) : new Error("Select a workspace.")}
      isEmpty={Boolean(pools.data && (pools.data.items?.length ?? 0) === 0)}
      emptyMessage="No quota pools configured."
      onRetry={() => {
        void pools.refetch();
        void alerts.refetch();
      }}
    >
      <div className="aw-banner aw-banner--caution" role="status">
        {OQ007_BANNER}
      </div>
      <table className="aw-table">
        <thead>
          <tr>
            <th>Pool</th>
            <th>Metric</th>
            <th>Availability</th>
            <th>Freshness</th>
          </tr>
        </thead>
        <tbody>
          {(pools.data?.items ?? []).map((pool: any) => (
            <tr key={pool.pool_id}>
              <td>{pool.name}</td>
              <td>
                {pool.metric} ({pool.unit})
              </td>
              <td>
                <UsageAvailabilityLabel availability={pool.availability} />
              </td>
              <td>{pool.freshness}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <h2>Alerts</h2>
      <ul>
        {(alerts.data?.items ?? []).map((alert: any) => (
          <li key={alert.alert_id}>
            {alert.pool_id} — <UsageAvailabilityLabel availability={alert.availability} />
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export function ActivityScreen() {
  const { workspaceId, projectId } = useWorkspace();
  const timeline = useQuery({
    queryKey: ["timeline", workspaceId, projectId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/timeline", {
        params: {
          path: { workspace_id: workspaceId! },
          query: projectId ? { project_id: projectId, limit: 50 } : { limit: 50 },
        },
      }),
  });
  const audit = useQuery({
    queryKey: ["audit", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/audit", {
        params: { path: { workspace_id: workspaceId! }, query: { limit: 50 } },
      }),
  });
  return (
    <QueryState
      heading="Activity and audit"
      isLoading={Boolean(workspaceId && (timeline.isLoading || audit.isLoading))}
      error={workspaceId ? (timeline.error ?? audit.error) : new Error("Select a workspace.")}
      isEmpty={Boolean(timeline.data && (timeline.data.items?.length ?? 0) === 0)}
      emptyMessage="No timeline events in scope."
      onRetry={() => {
        void timeline.refetch();
        void audit.refetch();
      }}
    >
      <h2>Timeline</h2>
      <ul>
        {(timeline.data?.items ?? []).map((ev: any) => (
          <li key={ev.audit_id}>
            {ev.action} — {ev.at}
          </li>
        ))}
      </ul>
      <h2>Audit</h2>
      <ul>
        {(audit.data?.items ?? []).map((row: any) => (
          <li key={row.audit_id}>
            {row.action} — {row.at}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export function SettingsScreen() {
  const { workspaceId } = useWorkspace();
  const { can } = usePermissions();
  const workspace = useQuery({
    queryKey: ["workspace", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  const members = useQuery({
    queryKey: ["members", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/members", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  const integrations = useQuery({
    queryKey: ["integrations", workspaceId],
    enabled: wsEnabled(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/integrations", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  return (
    <QueryState
      heading="Settings"
      isLoading={Boolean(
        workspaceId && (workspace.isLoading || members.isLoading || integrations.isLoading),
      )}
      error={workspaceId ? (workspace.error ?? members.error ?? integrations.error) : new Error("Select a workspace.")}
      isEmpty={false}
      emptyMessage=""
      onRetry={() => {
        void workspace.refetch();
        void members.refetch();
        void integrations.refetch();
      }}
    >
      {workspace.data ? (
        <div className="aw-surface">
          <p>
            Workspace {workspace.data.name} — role {workspace.data.role ?? "unknown"}
          </p>
        </div>
      ) : null}
      {can("members.manage") ? <p>Member administration controls visible.</p> : null}
      <h2>Members</h2>
      <ul>
        {(members.data?.items ?? []).map((m: any) => (
          <li key={m.membership_id}>
            {m.display_name} — {m.role}
          </li>
        ))}
      </ul>
      <h2>Integrations</h2>
      <ul>
        {(integrations.data?.items ?? []).map((i: any) => (
          <li key={i.integration_id}>
            {i.kind} — {i.status}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export function SearchScreen() {
  const { workspaceId, projectId } = useWorkspace();
  const [term, setTerm] = useStateQuery();
  const query = useQuery({
    queryKey: ["search", workspaceId, projectId, term],
    enabled: wsEnabled(workspaceId) && term.length >= 2,
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/search", {
        params: {
          path: { workspace_id: workspaceId! },
          query: {
            q: term,
            ...(projectId ? { project_id: projectId } : {}),
            limit: 40,
          },
        },
      }),
  });
  return (
    <section aria-labelledby="search-heading">
      <h1 id="search-heading">Search</h1>
      {!workspaceId ? <p role="status">Select a workspace.</p> : null}
      <form
        className="aw-surface"
        onSubmit={(e) => {
          e.preventDefault();
          void query.refetch();
        }}
      >
        <label>
          Query
          <input value={term} onChange={(e) => setTerm(e.target.value)} minLength={2} required />
        </label>
        <button type="submit">Search</button>
      </form>
      {query.isLoading ? <p role="status">Loading…</p> : null}
      {query.error ? (
        <div role="alert">
          {query.error instanceof Error ? query.error.message : "Search failed"}
        </div>
      ) : null}
      {query.data ? (
        <ul>
          {(query.data.items ?? []).map((hit: any) => (
            <li key={`${hit.ref.kind}-${hit.ref.id}`}>
              {hit.ref.kind}: {hit.title ?? hit.ref.id}
            </li>
          ))}
        </ul>
      ) : null}
      {query.data && (query.data.items?.length ?? 0) === 0 ? (
        <p role="status">No results in scope.</p>
      ) : null}
    </section>
  );
}

function useStateQuery(): [string, (v: string) => void] {
  return useState("");
}