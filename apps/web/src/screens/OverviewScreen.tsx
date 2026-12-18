import { Link } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { QueryState } from "../components/QueryState.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";

export function OverviewScreen() {
  const { workspaceId, projectId } = useWorkspace();

  const agents = useQuery({
    queryKey: ["agents", workspaceId],
    enabled: Boolean(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/agents", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });

  const tasks = useQuery({
    queryKey: ["ready-tasks", workspaceId, projectId],
    enabled: Boolean(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/available-tasks", {
        params: {
          path: { workspace_id: workspaceId! },
          query: projectId ? { project_id: projectId } : {},
        },
      }),
  });

  const conflicts = useQuery({
    queryKey: ["conflicts", workspaceId],
    enabled: Boolean(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/conflicts", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });

  const timeline = useQuery({
    queryKey: ["timeline", workspaceId],
    enabled: Boolean(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/timeline", {
        params: { path: { workspace_id: workspaceId! }, query: { limit: 20 } },
      }),
  });

  const loading = Boolean(
    workspaceId &&
      (agents.isLoading || tasks.isLoading || conflicts.isLoading || timeline.isLoading),
  );
  const error = agents.error ?? tasks.error ?? conflicts.error ?? timeline.error;

  return (
    <QueryState
      heading="Overview"
      isLoading={loading}
      error={workspaceId ? error : new Error("Select a workspace to continue.")}
      isEmpty={false}
      emptyMessage=""
      onRetry={() => {
        void agents.refetch();
        void tasks.refetch();
        void conflicts.refetch();
        void timeline.refetch();
      }}
    >
      <OverviewMetrics
        agents={agents.data?.items?.length ?? 0}
        ready={tasks.data?.items?.length ?? 0}
        conflicts={conflicts.data?.items?.length ?? 0}
        events={timeline.data?.items?.length ?? 0}
      />
    </QueryState>
  );
}

function OverviewMetrics({
  agents,
  ready,
  conflicts,
  events,
}: {
  agents: number;
  ready: number;
  conflicts: number;
  events: number;
}) {
  return (
    <div className="aw-surface">
      <ul>
        <li>
          <Link to="/agents">{agents} registered agents</Link>
        </li>
        <li>
          <Link to="/tasks">{ready} ready tasks</Link>
        </li>
        <li>
          <Link to="/conflicts">{conflicts} open conflicts</Link>
        </li>
        <li>
          <Link to="/reviews">Reviews and Git</Link>
        </li>
        <li>
          <Link to="/activity">{events} recent timeline events (page)</Link>
        </li>
      </ul>
    </div>
  );
}