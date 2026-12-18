import { useState, useSyncExternalStore } from "react";
import { onlineManager, useQuery } from "@tanstack/react-query";
import { Link } from "react-router";
import { hubGet } from "../api/client.ts";
import type { components } from "../api/schema.d.ts";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import "./search.css";

const searchPath = "/v1/workspaces/{workspace_id}/search";
const intervalMs = 5000;
type Page = components["schemas"]["SearchHitPage"];

const subscribeOnline = (onChange: () => void) => onlineManager.subscribe(onChange);
const isOnline = () => onlineManager.isOnline();

export function SearchScreen() {
  const { identity, identityError, workspaceId, projectId } = useWorkspace();
  const session = identity && !identityError
    ? [identity.deployment_incarnation, identity.principal_id, identity.web_session_id] : null;
  return (
    <section aria-labelledby="search-heading" className="aw-search">
      <h1 id="search-heading">Search</h1>
      {workspaceId && session ? (
        <SearchForm key={JSON.stringify([session, workspaceId, projectId])}
          session={session} workspaceId={workspaceId} projectId={projectId} />
      ) : <p role="status">Select an authorized workspace to search.</p>}
    </section>
  );
}

type Scope = { session: string[]; workspaceId: string; projectId: string | null };

function SearchForm(scope: Scope) {
  const [input, setInput] = useState("");
  const [term, setTerm] = useState("");
  const [cursor, setCursor] = useState<string | null>(null);
  const [submission, setSubmission] = useState(0);
  const online = useSyncExternalStore(subscribeOnline, isOnline);
  return <>
    <form className="aw-surface aw-search-form" onSubmit={(event) => {
      event.preventDefault();
      if (input.trim().length < 2) return;
      setTerm(input.trim());
      setCursor(null);
      setSubmission(n => n + 1);
    }}>
      <label>Query <input value={input} minLength={2} maxLength={200} required
        onChange={event => { setInput(event.target.value); setTerm(""); setCursor(null); }} /></label>
      <button type="submit">Search</button>
    </form>
    {!online ? <p role="status">Offline. Search results are hidden until access can be verified.</p> : term ? (
      <SearchResults key={JSON.stringify([term, cursor, submission])} {...scope}
        term={term} cursor={cursor} onPage={setCursor} />
    ) : null}
  </>;
}

function SearchResults({ session, workspaceId, projectId, term, cursor, onPage }: Scope & {
  term: string; cursor: string | null; onPage: (cursor: string | null) => void;
}) {
  const query = useQuery<Page>({
    queryKey: ["search", ...session, workspaceId, projectId, term, cursor],
    queryFn: ({ signal }) => hubGet(searchPath, {
      params: { path: { workspace_id: workspaceId }, query: {
        q: term, limit: 40, ...(projectId ? { project_id: projectId } : {}),
        ...(cursor ? { page_cursor: cursor } : {}),
      } },
      signal, cache: "no-store",
    }),
    // Search has no live event subscription. Revalidate the visible page
    // against the Hub, and don't retain results after the observer leaves.
    staleTime: 0, gcTime: 0, retry: false,
    refetchInterval: intervalMs, refetchIntervalInBackground: false,
    refetchOnMount: "always", refetchOnWindowFocus: "always", refetchOnReconnect: "always",
  });
  // A refetch error may coexist with previous successful data in Query.
  // It is not permission to keep displaying those results.
  if (query.isError) return <div role="alert">
    Search results are unavailable. <button type="button" onClick={() => void query.refetch()}>Retry</button>
    {cursor ? <button type="button" onClick={() => onPage(null)}>First page</button> : null}
  </div>;
  if (!query.data || !query.isFetchedAfterMount || query.isPaused) return <p role="status">Checking search results…</p>;
  return <>
    {query.data.items.length ? <ul>{query.data.items.map(hit => (
      <li key={hit.ref.kind + ":" + hit.ref.id}>
        {hit.ref.kind}: {hit.ref.kind === "task"
          ? <Link className="aw-task-link" to={`/tasks/${hit.ref.id}`}>{hit.title}</Link> : hit.title}
        {hit.snippet ? <p>{hit.snippet}</p> : null}
      </li>
    ))}</ul> : <p role="status">No results in scope.</p>}
    {cursor ? <button type="button" onClick={() => onPage(null)}>First page</button> : null}
    {query.data.next_cursor ? <button type="button" onClick={() => onPage(query.data!.next_cursor)}>Next page</button> : null}
  </>;
}
