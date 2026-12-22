# Product acceptance driver scaffold

Run `python -B tests/pending/run_acceptance.py` from the repository root for the inventory. Every case is `NOT_RUN` in inventory mode. The scaffold ships with an empty registry. A direct request for an unregistered case exits nonzero with no evidence response. Selecting such a case with the runner and a driver would produce `FAILED`, so use `--case` only for cases the executable has registered after implementation and independent review. [Pending acceptance contract](../README.md)

## Register and run a case

1. Use the case ID, owning task, steps and assertion names from [cases.json](../cases.json). Write a handler that takes a `CaseRequest` and performs the named scenario against the real release candidate. Add its exact case ID and callable to `CASE_HANDLERS` in `acceptance_driver.py`. Keep the mapping in reviewed source. Treat stdin case metadata as data.
2. Build or provision the exact target commit and record its full SHA and the provenance of the runtime artifacts. Record the independently reviewed driver revision and confirm the manifest it uses matches the runner's. Use the required real components for the case, approved test actors with appropriate scope, synthetic data where applicable, and resources isolated from production. Record the OS, component and tool versions, modes, redacted configuration and fixture setup, disposable storage, and any required test service versions. Check those prerequisites and the target revision before collecting observations.
3. Let the independent reviewer inspect and approve the exact driver revision and case implementation before selecting the case. From the repository root, run `python -B tests/pending/run_acceptance.py --driver "<audited-executable>" --case "<registered-case-id>"`. Repeat `--case` for additional audited cases. The runner starts one platform-executable file directly with no arguments, so use an audited entry point that can be launched that way on the test OS. The Python module provides the stdio entry point through `main()`.
4. For E2E-25, follow OQ-007 and the provider evidence requirements. Select it only after supported live evidence is available, the implementation is independently reviewed, and the run is separately authorized. Use the runner's `--include-provider` flag in that authorized run. [Acceptance matrix](../../../docs/07-engineering/ACCEPTANCE-CRITERIA.md)

## Evidence record and reporting

Return an `Observation` only after the case has actual Boolean observations for every named assertion and has stored the evidence. Use `false` for an observed failure. For a missing prerequisite, incomplete observation, or execution error, fail the driver and record the reason in the run report. The scaffold writes one format 1 response to stdout on success and echoes the case and run IDs. Reserve stdout for that response. A zero driver exit indicates successful evidence transport.

Store a redacted, stable, access-controlled evidence record per run that an independent reviewer can retrieve from `evidence_ref`. Use an opaque record ID or artifact reference without credentials or sensitive data. Include these fields in the record, outside the runner's JSON response.

| Field | Required content |
| --- | --- |
| Identity | Case ID, owning task, runner-issued run ID, full target SHA, reviewed driver revision and runtime artifact provenance. |
| Environment | Isolated setup, component and tool versions and modes, redacted configuration and fixture identifiers, and relevant service versions. |
| Reproduction | Exact command or reproducible steps, execution time and exit or observed outcome. |
| Observations | For every assertion, the Boolean result, how it was evaluated, and redacted logs or artifact references that support it. |
| Limits | Known gaps and anything the run could not observe. |

Redact before persisting or exposing evidence. Remove credentials, tokens, cookies, authorization headers, signed URLs, private identifiers and other sensitive values from records, attachments and diagnostics. Keep stable aliases where the reviewer needs to correlate events. Check that the reference resolves for the reviewer and that the retained evidence supports each reported result.

The runner labels matching positive results `DRIVER_REPORTED_PASS`. Independent verification against the exact candidate and evidence is required before reporting product acceptance. Inventory, syntax and protocol checks, Stage 0 results and mock observations provide no product acceptance evidence. Record pending or blocked cases and the reason in the run report. [Test strategy](../../../docs/07-engineering/TEST-STRATEGY.md) · [Review gates](../../../docs/07-engineering/REVIEW-GATES.md)
