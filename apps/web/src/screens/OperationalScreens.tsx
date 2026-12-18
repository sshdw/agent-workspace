import { Link } from "react-router";
import { skipToken, useQuery, type UseQueryResult } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";
import { QueryState } from "../components/QueryState.tsx";
import { GitProvenanceLabel, ReviewValidityLabel, UsageAvailabilityLabel } from "../components/StatusLabels.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { usePermissions } from "../hooks/usePermissions.ts";
import "./operational.css";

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
  const { workspaceId, projectId, identity, identityLoading, identityError } = useWorkspace();
  const { can } = usePermissions();
  const scope = workspaceId && !identityLoading && !identityError &&
    identity?.principal_id && identity.web_session_id && identity.deployment_incarnation
    ? [workspaceId, projectId, identity.principal_id, identity.web_session_id, identity.deployment_incarnation] as const
    : null;
  const params = scope ? {
    path: { workspace_id: scope[0] },
    ...(scope[1] ? { query: { project_id: scope[1] } } : {}),
  } : null;
  const readOptions = {
    gcTime: 0, staleTime: 0, retry: false,
    refetchOnMount: "always", refetchOnWindowFocus: "always", refetchOnReconnect: "always",
  } as const;
  const git = useQuery({
    ...readOptions,
    queryKey: ["git-links", scope],
    queryFn: params ? ({ signal }) =>
      hubGet("/v1/workspaces/{workspace_id}/git/links", {
        params, signal, cache: "no-store",
      }) : skipToken,
  });
  const externals = useQuery({
    ...readOptions,
    queryKey: ["external-ops", scope],
    queryFn: params ? ({ signal }) =>
      hubGet("/v1/workspaces/{workspace_id}/git/operations", {
        params, signal, cache: "no-store",
      }) : skipToken,
  });
  const ready = !!scope && git.isSuccess && externals.isSuccess &&
    !git.isPlaceholderData && !externals.isPlaceholderData &&
    git.fetchStatus === "idle" && externals.fetchStatus === "idle";

  return (
    <QueryState
      heading="Reviews and Git"
      isLoading={identityLoading || Boolean(scope && !ready && !git.error && !externals.error)}
      error={scope ? (git.error ?? externals.error) : new Error("Select an authenticated workspace.")}
      isEmpty={ready && !git.data?.items?.length && !externals.data?.items?.length}
      emptyMessage="No Git links or external operations in scope. Task reviews load on task detail."
      retryButtonClassName="aw-reviews-retry"
      onRetry={scope ? () => {
        void git.refetch();
        void externals.refetch();
      } : undefined}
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
          {(ready ? git.data?.items ?? [] : []).map((link: any) => (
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
        {(ready ? externals.data?.items ?? [] : []).map((op: any) => (
          <li key={op.external_operation_id}>
            {op.action} — {op.state}
          </li>
        ))}
      </ul>
    </QueryState>
  );
}

export { AgentsScreen } from "./AgentsScreen.tsx";

type CollectionRead<T> =
  | { state: "loading" | "offline" | "unconfirmed" }
  | { state: "error"; error: Error }
  | { state: "confirmed"; items: readonly T[] };

// A paused, absent, or stale cached projection is not an authorized empty
// response. Keep the distinction local to the independent read surfaces.
function collectionRead<T>(query: UseQueryResult<{ items: readonly T[] }>): CollectionRead<T> {
  if (query.fetchStatus === "fetching") return { state: "loading" };
  if (query.isError) return { state: "error", error: query.error };
  if (query.fetchStatus === "paused") return { state: "offline" };
  if (query.isSuccess && !query.isPlaceholderData && Array.isArray(query.data?.items)) {
    return { state: "confirmed", items: query.data.items };
  }
  return { state: "unconfirmed" };
}

type InboxRow = {
  inbox_item_id: string;
  kind: string;
  delivery_status: string;
  read_status: string;
  processing_status: string;
};

export function InboxScreen() {
  const { workspaceId, identity, identityError } = useWorkspace();
  const enabled = Boolean(workspaceId && identity && !identityError);
  const inbox = useQuery({
    queryKey: ["inbox", workspaceId, identity?.principal_id, identity?.web_session_id, identity?.deployment_incarnation],
    enabled, gcTime: 0, staleTime: 0, retry: false,
    queryFn: ({ signal }) =>
      hubGet("/v1/workspaces/{workspace_id}/inbox", {
        signal, cache: "no-store",
        params: { path: { workspace_id: workspaceId! } },
      }),
  });
  const read = collectionRead<InboxRow>(inbox);
  return (
    <QueryState
      heading="Inbox"
      isLoading={enabled && read.state === "loading"}
      error={enabled ? (read.state === "error" ? read.error : null) : new Error("Select an authenticated workspace.")}
      isEmpty={read.state === "confirmed" && !read.items.length}
      emptyMessage="Inbox is empty."
      retryButtonClassName="aw-reviews-retry"
      onRetry={enabled ? () => void inbox.refetch() : undefined}
    >
      {read.state === "confirmed" ? (
        <ul>
          {read.items.map(item => (
            <li key={item.inbox_item_id}>
              {item.kind} — delivery {item.delivery_status}, read {item.read_status}, processing {item.processing_status}
            </li>
          ))}
        </ul>
      ) : (
        <p role="status">{read.state === "offline" ? "Offline. Waiting to verify Inbox." : "No verified Inbox response."}</p>
      )}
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
      <div className="aw-usage">
        <table className="aw-table aw-usage-table" role="table" aria-label="Quota pools">
          <thead role="rowgroup">
            <tr role="row">
              <th role="columnheader" scope="col">Pool</th>
              <th role="columnheader" scope="col">Metric</th>
              <th role="columnheader" scope="col">Availability</th>
              <th role="columnheader" scope="col">Freshness</th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            {(pools.data?.items ?? []).map((pool: any) => (
              <tr key={pool.pool_id} role="row">
                <td role="cell">
                  <span className="aw-usage-field" aria-hidden="true">Pool</span>
                  <span>{pool.name}</span>
                </td>
                <td role="cell">
                  <span className="aw-usage-field" aria-hidden="true">Metric</span>
                  <span>{pool.metric} ({pool.unit})</span>
                </td>
                <td role="cell">
                  <span className="aw-usage-field" aria-hidden="true">Availability</span>
                  <UsageAvailabilityLabel availability={pool.availability} />
                </td>
                <td role="cell">
                  <span className="aw-usage-field" aria-hidden="true">Freshness</span>
                  <span>{pool.freshness}</span>
                </td>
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
      </div>
    </QueryState>
  );
}

type ActivityRow = { audit_id: string; action: string; at: string };
function ActivityPanel({ title, read, retry }: {
  title: "Timeline" | "Audit";
  read: CollectionRead<ActivityRow>;
  retry: () => void;
}) {
  const label = title.toLowerCase();
  const retryButton = <button className="aw-reviews-retry" type="button" onClick={retry}>Retry {label}</button>;
  return (
    <section aria-label={title}>
      <h2>{title}</h2>
      {read.state === "loading" ? <p role="status" aria-busy="true">Loading…</p> : read.state === "error" ? (
        <div role="alert">
          <p>{title} unavailable: {read.error instanceof Error ? read.error.message : "request failed"}.</p>
          {read.error instanceof HubRequestError && read.error.requestId ? <p>Request ID: {read.error.requestId}</p> : null}
          {retryButton}
        </div>
      ) : read.state === "confirmed" ? (
        read.items.length ? (
          <ul>{read.items.map(row => <li key={row.audit_id}>{row.action} — {row.at}</li>)}</ul>
        ) : <p role="status">No {label} records in scope.</p>
      ) : (
        <div>
          <p role="status">
            {read.state === "offline" ? `Offline. Waiting to verify ${label}.` : `No verified ${label} response.`}
          </p>
          {retryButton}
        </div>
      )}
    </section>
  );
}

export function ActivityScreen() {
  const { workspaceId, projectId, identity, identityError } = useWorkspace();
  const enabled = Boolean(workspaceId && identity && !identityError);
  const scope = [workspaceId, projectId, identity?.principal_id, identity?.web_session_id, identity?.deployment_incarnation];
  const params = {
    path: { workspace_id: workspaceId! },
    query: projectId ? { project_id: projectId, limit: 50 } : { limit: 50 },
  };
  const timeline = useQuery({
    queryKey: ["timeline", ...scope], enabled, gcTime: 0, staleTime: 0, retry: false,
    queryFn: ({ signal }) => hubGet("/v1/workspaces/{workspace_id}/timeline", { params, signal, cache: "no-store" }),
  });
  // Audit is a separate permission and feature. Its failure must stay visible
  // without replacing a successful timeline, and vice versa.
  const audit = useQuery({
    queryKey: ["audit", ...scope], enabled, gcTime: 0, staleTime: 0, retry: false,
    queryFn: ({ signal }) => hubGet("/v1/workspaces/{workspace_id}/audit", { params, signal, cache: "no-store" }),
  });
  return (
    <section aria-labelledby="page-heading">
      <h1 id="page-heading">Activity and audit</h1>
      {!enabled ? <p role="alert">Select an authenticated workspace.</p> : <>
        <ActivityPanel title="Timeline" read={collectionRead<ActivityRow>(timeline)} retry={() => void timeline.refetch()} />
        <ActivityPanel title="Audit" read={collectionRead<ActivityRow>(audit)} retry={() => void audit.refetch()} />
      </>}
    </section>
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

export { SearchScreen } from "./SearchScreen.tsx";
