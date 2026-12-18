import { Link, Route, Routes, useParams } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { ReactFlow, type Edge, type Node } from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { hubGet } from "../api/client.ts";
import { QueryState } from "../components/QueryState.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { TaskCreateForm } from "../components/TaskCreateForm.tsx";
import { TaskDetailScreen } from "./TaskDetailScreen.tsx";

function taskListQuery(workspaceId: string, projectId: string | null) {
  return {
    queryKey: ["tasks", workspaceId, projectId],
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/tasks", {
        params: {
          path: { workspace_id: workspaceId },
          query: projectId ? { project_id: projectId } : {},
        },
      }),
  };
}

export function TasksScreen() {
  return (
    <Routes>
      <Route index element={<TasksListView />} />
      <Route path="graph" element={<TasksGraphView />} />
      <Route path=":taskId" element={<TaskDetailScreen />} />
    </Routes>
  );
}

function TasksListView() {
  const { workspaceId, projectId } = useWorkspace();
  const query = useQuery({
    ...taskListQuery(workspaceId!, projectId),
    enabled: Boolean(workspaceId),
  });

  return (
    <QueryState
      heading="Tasks"
      isLoading={Boolean(workspaceId && query.isLoading)}
      error={workspaceId ? query.error : new Error("Select a workspace.")}
      isEmpty={false}
      emptyMessage=""
      onRetry={() => void query.refetch()}
    >
      <p>
        <Link className="aw-task-link" to="/tasks/graph">Graph view</Link>
      </p>
      {Array.isArray(query.data?.items) ? <TaskCreateForm initiallyOpen={query.data.items.length === 0} /> : null}
      {!Array.isArray(query.data?.items) ? <p role="status">Waiting for the task list.</p>
        : query.data.items.length === 0 ? <p role="status">No tasks match these filters.</p> : (
      <div className="aw-task-list">
        <table className="aw-table aw-task-table" role="table" aria-label="Tasks">
          <thead role="rowgroup">
            <tr role="row">
              <th role="columnheader" scope="col">Title</th>
              <th role="columnheader" scope="col">State</th>
              <th role="columnheader" scope="col">Priority</th>
              <th role="columnheader" scope="col">Updated</th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            {(query.data?.items ?? []).map((task: any) => (
              <tr role="row" key={task.task_id}>
                <td role="cell">
                  <span className="aw-task-field" aria-hidden="true">Title</span>
                  <Link className="aw-task-link" to={`/tasks/${task.task_id}`}>{task.title}</Link>
                </td>
                <td role="cell">
                  <span className="aw-task-field" aria-hidden="true">State</span>
                  {task.status}
                </td>
                <td role="cell">
                  <span className="aw-task-field" aria-hidden="true">Priority</span>
                  {task.priority}
                </td>
                <td role="cell">
                  <span className="aw-task-field" aria-hidden="true">Updated</span>
                  <time className="aw-mono" dateTime={task.updated_at}>{task.updated_at}</time>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      )}
    </QueryState>
  );
}

function TasksGraphView() {
  const { workspaceId, projectId } = useWorkspace();
  const query = useQuery({
    ...taskListQuery(workspaceId!, projectId),
    enabled: Boolean(workspaceId),
  });

  const tasks = query.data?.items ?? [];
  const nodes: Node[] = tasks.map((t: any, index: number) => ({
    id: t.task_id,
    position: { x: (index % 4) * 220, y: Math.floor(index / 4) * 120 },
    data: { label: t.title },
    style: { border: t.parent_task_id ? "2px dashed var(--aw-caution-fg)" : "1px solid var(--aw-rule)" },
  }));
  const edges: Edge[] = [];
  for (const t of tasks) {
    if (t.parent_task_id) {
      edges.push({
        id: `decomp-${t.parent_task_id}-${t.task_id}`,
        source: t.parent_task_id,
        target: t.task_id,
        label: "decomposition",
        animated: false,
      });
    }
    for (const dep of t.dependency_ids ?? []) {
      edges.push({
        id: `pred-${dep}-${t.task_id}`,
        source: dep,
        target: t.task_id,
        label: "predecessor",
        style: { strokeDasharray: "4 2" },
      });
    }
  }

  return (
    <QueryState
      heading="Task graph"
      isLoading={Boolean(workspaceId && query.isLoading)}
      error={workspaceId ? query.error : new Error("Select a workspace.")}
      isEmpty={tasks.length === 0}
      emptyMessage="No tasks to graph."
      onRetry={() => void query.refetch()}
    >
      <p>
        <Link className="aw-task-link" to="/tasks">List view</Link> — solid borders: tasks; dashed nodes: decomposition children; dashed edges: predecessors.
      </p>
      <div style={{ height: 480 }} className="aw-surface" aria-label="Task dependency graph">
        <ReactFlow nodes={nodes} edges={edges} fitView nodesDraggable={false} />
      </div>
    </QueryState>
  );
}

export function useTaskIdParam() {
  return useParams<{ taskId: string }>().taskId;
}