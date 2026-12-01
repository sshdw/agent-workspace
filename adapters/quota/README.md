# Local quota fixture

This directory is not a provider client and cannot be registered for production.

- Source binding: `aw.fixture.quota.nonproduction`
- The binding is an explicit non-production fixture. Hub may treat only this binding as verified.
- Live host telemetry is **BLOCKED**. OQ-007 remains open.
- E2E-25 is **BLOCKED** until an owner-approved live adapter run exists.
- Do not shell out to `agy`, `codex`, or any other provider CLI from this sample.

`refuse-registration` exits with a refusal. It does not contact a provider.
