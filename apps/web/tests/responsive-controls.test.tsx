import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router";
import { afterEach, expect, it, vi } from "vitest";
import { SignInScreen } from "../src/screens/EntryScreen.tsx";
import { ReviewsGitScreen, UsageScreen } from "../src/screens/OperationalScreens.tsx";

const api = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn(), setCsrf: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({
  hubGet: api.get, hubPost: api.post, setCsrfToken: api.setCsrf,
}));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => ({
    workspaceId: "w", projectId: null, refreshIdentity: vi.fn(),
    identity: { principal_id: "reader", web_session_id: "session", deployment_incarnation: "deployment" },
    identityLoading: false, identityError: null,
  }),
}));

function mount(screen: ReactNode) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><MemoryRouter>{screen}</MemoryRouter></QueryClientProvider>);
  return client;
}
afterEach(() => { cleanup(); vi.resetAllMocks(); });

it("keeps the sign-in form fields labeled and eligible for credential autofill", () => {
  const client = mount(<SignInScreen />);
  const email = screen.getByRole("textbox", { name: "Email" });
  const password = screen.getByLabelText("Password", { selector: "input" });
  const signIn = screen.getByRole("button", { name: "Sign in" });
  expect(email).toHaveAttribute("autocomplete", "username");
  expect(password).toHaveAttribute("autocomplete", "current-password");
  expect(signIn).toHaveAttribute("type", "submit");
  expect(email.closest("form")).toBe(signIn.closest("form"));
  expect(password.closest("form")).toBe(signIn.closest("form"));
  client.clear();
});

it("preserves four column headers and one source row with nonduplicated compact labels", async () => {
  api.get.mockImplementation(async (path: string) => {
    if (path.endsWith("/pools")) {
      return { items: [{
        pool_id: "p", name: "Unknown fixture", metric: "tokens", unit: "tokens",
        availability: "unknown", freshness: "unknown",
      }] };
    }
    if (path.endsWith("/alerts")) return { items: [] };
    throw new Error("Unexpected Usage route");
  });
  const client = mount(<UsageScreen />);
  const table = await screen.findByRole("table", { name: "Quota pools" });
  const columns = ["Pool", "Metric", "Availability", "Freshness"];
  expect(within(table).getAllByRole("columnheader").map((el) => el.textContent)).toEqual(columns);
  const rows = within(table).getAllByRole("row");
  expect(rows).toHaveLength(2);
  const cells = within(rows[1]!).getAllByRole("cell");
  expect(cells.map((cell) => cell.querySelector('[aria-hidden="true"]')?.textContent)).toEqual(columns);
  expect(within(rows[1]!).getByText("Unknown fixture")).toBeInTheDocument();
  expect(within(rows[1]!).getByTestId("usage-availability-label")).toHaveTextContent("Unknown");
  expect(screen.getByText(/Live provider telemetry is blocked on OQ-007/)).toBeInTheDocument();
  client.clear();
});

it("keeps the Reviews & Git retry as a native button that repeats the existing reads", async () => {
  api.get.mockImplementation(async (path: string) => {
    if (path.endsWith("/links")) throw new Error("Git read unavailable");
    if (path.endsWith("/operations")) return { items: [] };
    return { role: "owner" };
  });
  const client = mount(<ReviewsGitScreen />);
  const retry = await screen.findByRole("button", { name: "Retry" });
  expect(retry).toHaveClass("aw-reviews-retry");
  fireEvent.click(retry);
  await waitFor(() => {
    for (const path of ["links", "operations"]) {
      expect(api.get.mock.calls.filter(([request]) => request.endsWith("/" + path))).toHaveLength(2);
    }
  });
  client.clear();
});
