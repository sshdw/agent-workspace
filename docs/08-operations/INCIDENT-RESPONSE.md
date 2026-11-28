# Incident response

Status **Proposed** · Owner **Operations contract owner** · Revision **1** · 2026-11-28  
Requirements [Concept §§9, 39–40, 43](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-008](../../DECISION-LOG.md), [threat model](../05-reliability-security/THREAT-MODEL.md), [backup and restore](../05-reliability-security/BACKUP-RESTORE.md), [privacy](../05-reliability-security/PRIVACY-TELEMETRY.md)

## Severity levels

| Level | Examples | Initial response |
| --- | --- | --- |
| S1 Critical | Suspected data breach, cross-tenant disclosure, production data loss | Immediate revoke, isolate, owner notify within 1 h |
| S2 Major | Hub unavailable, auth bypass attempt succeeded, restore failure | Mitigate within 4 h; staged communication |
| S3 Minor | Elevated error rate, single-tenant degradation, stale quota only | Business-hours remediation |
| S4 Low | Documentation drift, non-production defect | Track in backlog |

## Roles

- **Incident commander** — coordinates timeline, decisions, and external comms
- **Technical lead** — executes runbooks, preserves evidence
- **Product owner** — scope, customer impact, release hold
- **Security** — breach assessment, regulator obligations if any

## Response phases

1. **Detect** — alerts from [OBSERVABILITY.md](OBSERVABILITY.md), user report, audit anomaly
2. **Triage** — classify severity; open incident record with UTC start time
3. **Contain** — per threat model: revoke compromised credentials, end affected claims, close streams, pause dispatch and external integrations
4. **Eradicate** — patch, rotate secrets, remove malicious artifacts, block attacker paths
5. **Recover** — restore or forward-fix; new deployment incarnation; validate readiness
6. **Learn** — post-incident review within 5 business days; update runbooks and tests

## Containment actions (authorized)

- Revoke exact session, token, or workspace authority; do not blanket-lock unrelated tenants
- Invalidate leases under workspace fence; enqueue recovery for affected attempts
- Isolate compromised host or connector from production network
- Preserve redacted logs and audit exports before rotation destroys proof
- Hub revocation does **not** attest local process state; coordinate Runner shutdown separately where supported

## Data breach considerations

Assume breach if unauthorized read of workspace data, artifact bytes, or audit exports is plausible. Preserve evidence chain. Notify affected workspace owners and product owner. Do not publish undigested logs externally. Provider subscription credentials were not in Hub scope if invariants held; verify.

## Restore-related incidents

If incident involves backup corruption, partial restore, or ambiguous external effects, follow [BACKUP-RESTORE.md](../05-reliability-security/BACKUP-RESTORE.md) unknown-effect handling. No blind replay of client queues from the lost interval.

## Communication

- Internal: incident channel with commander, timeline, and action log
- External: owner-approved messaging only; no secret or token detail in tickets
- Regulatory: owner decides if applicable; legal not specified in Stage 0

## Evidence and closure

Close when:

- Root cause documented with reproducibility or explicit unknown
- Corrective tasks filed with owners
- Monitoring confirms normal SLOs
- Security-sensitive defects have regression tests scheduled or landed

Cross-links: [runbooks](RUNBOOKS.md), [release checklist](RELEASE-CHECKLIST.md), [open question OQ-007](../00-governance/OPEN-QUESTIONS.md).