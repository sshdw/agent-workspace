import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { ReactFlow, type Edge, type Node } from "@xyflow/react";
import { createRoot } from "react-dom/client";
import { BrowserRouter, Link, Route, Routes } from "react-router";
import { readProbe } from "./api.ts";
import "@xyflow/react/dist/style.css";

const queryClient = new QueryClient();
const nodes: Node[] = [
  { id: "first", position: { x: 0, y: 0 }, data: { label: "Fixture input" } },
  { id: "second", position: { x: 0, y: 100 }, data: { label: "Fixture output" } },
];
const edges: Edge[] = [{ id: "dependency", source: "first", target: "second" }];

function Probe() {
  const query = useQuery({
    queryKey: ["probe"],
    queryFn: ({ signal }) => readProbe(window.location.origin, signal),
    retry: false,
  });
  if (query.isPending) return <p role="status">Reading the probe…</p>;
  if (query.isError) return <p role="alert">The probe is unavailable.</p>;
  return <p role="status">{query.data.ready ? "Ready" : "Unavailable"}</p>;
}

const root = document.getElementById("root");
if (!root) throw new Error("Missing spike root");

createRoot(root).render(
  <QueryClientProvider client={queryClient}>
    <BrowserRouter>
      <nav aria-label="Spike routes">
        <Link to="/">API probe</Link>{" "}
        <Link to="/graph">Graph fixture</Link>
      </nav>
      <Routes>
        <Route path="/" element={<Probe />} />
        <Route path="/graph" element={
          <div style={{ height: 360 }} aria-label="Graph fixture">
            <ReactFlow nodes={nodes} edges={edges} nodesDraggable={false} fitView />
          </div>
        } />
      </Routes>
    </BrowserRouter>
  </QueryClientProvider>,
);
