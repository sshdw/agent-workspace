# Git worktree verification PoC

`python -B verification/git-worktree/check_worktree.py` exited 0 on Windows, 2026-11-28, using `git version 2.55.0.windows.3`. The script makes and deletes only its own disposable checkout set under `.ai/`. It disables hooks, commit signing and automatic CRLF conversion for its synthetic Git commands.

The verified cases were a linked worktree sharing common Git metadata, an independent clone using the same canonical branch and starting revision, distinct exact worktree metadata paths, no cross-checkout file mutation, and a binary-capable recovery patch that passes `git apply --check --index` before applying to the selected independent checkout. The test uses the installed Git CLI. No external Git host or personal repository is involved. [Pinned upstream source, license and alternatives](../../docs/04-integrations/REFERENCE-IMPLEMENTATIONS.md#6-git-worktree-status-and-patch-handling)

This is evidence for the identity and patch primitives, separately from Hub conflict coordination or external Git host verification. Full OQ-003 policy enforcement, path normalization on each supported platform, optional connector evidence and E2E-06/10 were `NOT_RUN` because product runtime contracts have yet to be implemented.
