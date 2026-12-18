import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRoot } from "react-dom/client";
import { createBrowserRouter } from "react-router";
import { RouterProvider } from "react-router/dom";
import { onUnauthorized, setCsrfToken } from "./api/client.ts";
import { WorkspaceProvider } from "./context/WorkspaceContext.tsx";
import { AppRoutes } from "./routes.tsx";
import "./styles/tokens.css";

const queryClient = new QueryClient({
  defaultOptions: {
    queries: { staleTime: 15_000, retry: false },
  },
});

onUnauthorized(() => {
  setCsrfToken(null);
  queryClient.clear();
});

const root = document.getElementById("root");
if (!root) throw new Error("Missing application root");

const router = createBrowserRouter([{
  path: "*",
  element: <WorkspaceProvider><AppRoutes /></WorkspaceProvider>,
}]);

createRoot(root).render(
  <QueryClientProvider client={queryClient}>
    <RouterProvider router={router} />
  </QueryClientProvider>,
);