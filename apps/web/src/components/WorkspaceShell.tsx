import { useLayoutEffect, useRef } from "react";
import { Link, Outlet, useLocation } from "react-router";
import { skipToken, useQuery } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";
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

const UNLISTED_PROJECT = "unlisted-current-project";

function projectScopeLost(error: unknown) {
  return error instanceof HubRequestError &&
    ([401, 403, 404].includes(error.status) ||
      (error.status === 409 && error.code === "scope_changed"));
}

export function WorkspaceShell() {
  const location = useLocation();
  const { identity, identityLoading, identityError, workspaceId, setWorkspaceId, projectId, setProjectId } = useWorkspace();
  const { can } = usePermissions();

  const workspaces = useQuery({
    queryKey: ["workspaces"],
    queryFn: () => hubGet("/v1/workspaces"),
  });

  const binding = identity?.principal_id && identity.web_session_id && identity.deployment_incarnation
    ? [identity.principal_id, identity.web_session_id, identity.deployment_incarnation] as const
    : null;
  const scope = workspaceId && binding && !identityLoading && !identityError
    ? [workspaceId, ...binding] as const : null;
  const projects = useQuery({
    queryKey: ["projects", scope],
    gcTime: 0,
    staleTime: 0,
    retry: false,
    refetchOnMount: "always",
    refetchOnWindowFocus: "always",
    refetchOnReconnect: "always",
    queryFn: scope ? ({ signal }) =>
      hubGet("/v1/workspaces/{workspace_id}/projects", {
        signal, cache: "no-store",
        params: { path: { workspace_id: scope[0] } },
      }) : skipToken,
  });
  // A failed refetch keeps prior data in TanStack Query. It cannot prove
  // current visibility, even if it was fetched by this exact session.
  const projectListReady = !!scope && projects.isSuccess && !projects.isPlaceholderData &&
    projects.fetchStatus === "idle" && Array.isArray(projects.data?.items);
  const visibleProjects = projectListReady ? projects.data.items : [];
  const selectedProject = visibleProjects.some((p: any) => p.project_id === projectId) ? projectId : null;
  const completePage = projectListReady && projects.data.next_cursor === null;
  const unlistedSelection = projectListReady && !completePage && !!projectId && !selectedProject;
  const observedIdentity = binding ? JSON.stringify(binding) : null;
  const lastScope = useRef({ workspaceId, observedIdentity });
  const scopeLost = projectScopeLost(identityError) || projectScopeLost(projects.error);
  useLayoutEffect(() => {
    const previous = lastScope.current;
    const changed = previous.workspaceId !== workspaceId ||
      (previous.observedIdentity !== null && observedIdentity !== null &&
        previous.observedIdentity !== observedIdentity);
    lastScope.current = { workspaceId, observedIdentity: observedIdentity ?? previous.observedIdentity };
    // A transient failure or a truncated first page says nothing about the
    // saved selection. Retain that narrower intent until authority changes.
    if (projectId && (changed || scopeLost || (completePage && !selectedProject))) {
      setProjectId(null);
    }
  }, [workspaceId, observedIdentity, projectId, scopeLost, completePage, selectedProject, setProjectId]);

  const projectLabel = projectListReady ? "All projects"
    : scope && projects.isFetching ? "Checking projects…"
    : workspaceId ? "Projects unavailable" : "Select a workspace";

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
            onChange={(e) => {
              setProjectId(null);
              setWorkspaceId(e.target.value || null);
            }}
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
            value={selectedProject ?? (unlistedSelection ? UNLISTED_PROJECT : "")}
            onChange={(e) => {
              if (e.target.value !== UNLISTED_PROJECT) setProjectId(e.target.value || null);
            }}
            aria-label="Project"
            disabled={!projectListReady}
          >
            <option value="">{projectLabel}</option>
            {unlistedSelection ? <option value={UNLISTED_PROJECT} disabled>Current project (not on this page)</option> : null}
            {visibleProjects.map((p: any) => (
              <option key={p.project_id} value={p.project_id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>
        {scope && projects.isError ? (
          <div>
            <p role="status">Project access could not be verified.</p>
            <button type="button" style={{ minHeight: 44 }} onClick={() => void projects.refetch()}>
              Retry projects
            </button>
          </div>
        ) : null}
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