# TASK-09 routing: synthetic browser evidence

**Historical boundary — not candidate evidence.** This record is bound to PR #25 baseline `f22520edd54db825115967e4f8e7ec01d3467ec1` and capture snapshot `75ab722904c81de6eda777fba9cec7b70707cc83`; observations must not be carried forward as evidence for a later candidate without a fresh authorized run.

The comparison uses real Chromium 156.0.8078.79, Hub, and PostgreSQL 18.7.
The baseline is `f22520edd54db825115967e4f8e7ec01d3467ec1` (PR #25); the capture
code snapshot is `75ab722904c81de6eda777fba9cec7b70707cc83`.
The enclosing draft PR records verification and CI on the exact published head.

All actors and records are synthetic. Hub and browser process state was reset
between phases; the paired database, fixture rows and visibility, local storage
backing the service, and runtime configuration were preserved. Canonical writes seeded the test data where routes exist; test-only
PostgreSQL rows seeded otherwise unavailable Inbox delivery writes. No HTTP
response was mocked. [HTTP receipt](http.json).

| Screen | Before | After | Screen evidence |
|---|---|---|---|
| Projects | GET Projects 405, Allow: POST, no typed error | GET Projects 200; project options render, selection filters Tasks | [HTTP receipt](http.json) |
| Reviews & Git | GET operations 405, Allow: POST, no typed error; links 200 | Operations 200 and links 200; synthetic reported commit and create_branch intent render | [Before](before-git.png) · [After](after-git.png) |
| Activity / Timeline | Timeline and Audit GET 404, absent Allow and typed error | Both GET 404; separate truthful unavailable states. Timeline remains blocked | [HTTP receipt](http.json) |
| Inbox | Inbox and companion Messages GET 404, absent Allow and typed error | Inbox 200 with the addressed notification and independent delivery/read/processing states; the unused Messages request is not sent | [HTTP receipt](http.json) |

A current workspace member without the restricted-project grant saw only the
shared project, no restricted Git records and only their own visible inbox
receipt. The foreign authenticated actor's readable collections returned
concealed typed `404 not_found`. Retention and actor/workspace/grant/fence
regressions are in PostgreSQL integration tests. Timeline project isolation and
full TASK-09 remain unverified. Only the Git screenshot pair is published here. The remaining screen results are recorded in text and the sanitized HTTP receipt. No SSE, OQ-007, staging or release claim.

[Real same-document membership revocation receipt](revocation.json): the selected
project and witnessed Git commit/intent disappear after the genuine revocation
and subsequent typed 404s. A separate same-tab identity switch showed no
protected frames in the nine observed DOM samples.
