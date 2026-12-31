# Luxion Management

Read MEMORY.MD for the documentation map and Walkthrough.MD for the current handoff. Read DEVELOPMENT-SCOPE.md for MVP scope, ownership, and module contracts, and DEVELOPMENT-PLAN.md for UAT and release gates. Record completed changes and verified outcomes in LOG.MD.

Coordinate shared types, dependencies, the entry point, and cross-module changes with the lead. Delegate only when requested. Assign a module owner before parallel edits.

Use simulated CLIs for routine development and tests. Make live provider calls only when authorized for the task and after verifying the intended subscription, permissions, and credit settings. Keep credentials in the providers' existing sign-in mechanisms.

Routing and queue management are deterministic. A confirmed run launches at most one selected provider. Planning requires an explicit user action, and a draft plan does not launch its tasks. Scope file access to the selected project and permission mode. Stop rather than fall back to another provider, an API key, or extra credits.
