import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  GitProvenanceLabel,
  PermissionDeniedMessage,
  UsageAvailabilityLabel,
} from "../src/components/StatusLabels.tsx";

describe("truthful UI states", () => {
  it("renders permission denied from server-shaped denial", () => {
    render(<PermissionDeniedMessage message="scope missing: tasks.create" />);
    expect(screen.getByTestId("permission-denied")).toHaveTextContent(
      "don't have access",
    );
    expect(screen.getByText(/tasks.create/)).toBeInTheDocument();
  });

  it("renders usage unknown without implying healthy quota", () => {
    render(<UsageAvailabilityLabel availability="unknown" />);
    const label = screen.getByTestId("usage-availability-label");
    expect(label).toHaveTextContent("Unknown");
    expect(label.className).toContain("neutral");
  });

  it("distinguishes reported from verified git provenance", () => {
    const { rerender } = render(<GitProvenanceLabel state="reported" />);
    expect(screen.getByTestId("git-provenance-label")).toHaveTextContent("Reported");
    rerender(<GitProvenanceLabel state="verified" />);
    expect(screen.getByTestId("git-provenance-label")).toHaveTextContent("Verified");
  });
});