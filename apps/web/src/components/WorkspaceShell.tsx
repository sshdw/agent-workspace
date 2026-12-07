import { Link, Outlet, useLocation } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { SyncStatus } from "./SyncStatus.tsx";
import { usePermissions } from "../hooks/usePermissions.ts";

const NAV: { to: string; label: string; scope?: string }[] = [
  { to: "/", label: "Overview" },
  { to: "/tasks", label: "Tasks", scope: "tasks.read" },
  { to: "/conflicts", label: "Conflicts", scope: "resources.read" },
  { to: "/reviews", label: "Reviews & Git", scope: "git.read" },
  { to: "/agents", label: "Agents", scope: "agents.read" },
  { to: "/inbox", label: "Inbox", scope: "inbox.read" },
  { to: "/knowledge", label: "Knowledge", scope: "knowledge.read" },
  { to: "/artifacts", label: "Artifacts", scope: "artifacts.read" },
  { to: "/usage", label: "Usage", scope: "quota.read" },
  { to: "/activity", label: "Activity", scope: "events.read" },
  { to: "/search", label: "Search", scope: "workspace.read" },
  { to: "/settings", label: "Settings", scope: "workspace.read" },
];

export function WorkspaceShell() {
  const location = useLocation();
  const { identity, workspaceId, setWorkspaceId, projectId, setProjectId } = useWorkspace();
  const { can } = usePermissions();

  const workspaces = useQuery({
    queryKey: ["workspaces"],
    queryFn: () => hubGet("/v1/workspaces"),
  });

  const projects = useQuery({
    queryKey: ["projects", workspaceId],
    enabled: Boolean(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/projects", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });

  return (
    <div className="aw-shell">
      <nav className="aw-nav" aria-label="Workspace">
        <p>
          <strong>{identity?.display_name ?? "…"}</strong>
        </p>
        <label>
          Workspace{" "}
          <select
            value={workspaceId ?? ""}
            onChange={(e) => setWorkspaceId(e.target.value || null)}
            aria-label="Workspace"
          >
            <option value="">Select…</option>
            {(workspaces.data?.items ?? []).map((w: any) => (
              <option key={w.workspace_id} value={w.workspace_id}>
                {w.name}
              </option>
            ))}
          </select>
        </label>
        <label>
          Project{" "}
          <select
            value={projectId ?? ""}
            onChange={(e) => setProjectId(e.target.value || null)}
            aria-label="Project"
            disabled={!workspaceId}
          >
            <option value="">All projects</option>
            {(projects.data?.items ?? []).map((p: any) => (
              <option key={p.project_id} value={p.project_id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>
        <ul style={{ listStyle: "none", padding: 0, margin: "16px 0" }}>
          {NAV.filter((item) => !item.scope || can(item.scope)).map((item: any) => (
            <li key={item.to}>
              <Link to={item.to} aria-current={location.pathname === item.to ? "page" : undefined}>
                {item.label}
              </Link>
            </li>
          ))}
        </ul>
        <Link to="/account">Account</Link>
      </nav>
      <div className="aw-main">
        {workspaceId ? <SyncStatus /> : null}
        <Outlet />
      </div>
    </div>
  );
}