# 0006. Legacy user migration: rationale

## Context

On 2026-12-12 the InterServer host (162.35.32.134) runs the live Naivolt website backend: a self hosted Supabase stack moved there from Supabase cloud on 2026-12-06. It holds 363 users (all email and password, 349 confirmed), ₦52,174 in naira balances across 80 users, zero crypto balances, 1,945 transactions, five withdrawals (none pending) and no Paystack dedicated accounts. Money is a column on `profiles`. Money writes are blocked for client roles by triggers, so only the website's server gateway can move it.

Our Rust backend is the long term system of record (decided with the engineer): double entry ledger, email or SMS code sign in, no passwords. The engineer chose a gradual rollout (users move at their own pace), change capture for the sync, moving balances on first new app sign in, importing history read only, and blocking the old account after the move.

The core risk is double spend. Two systems that can both spend one balance will eventually both spend it. Everything here follows from making the owner of each user's naira unambiguous at every instant.

## Options considered

### Sync mechanism
1. **Logical decoding via `wal2json`** (first choice, replaced after the cross check). It catches every change, but needs the REPLICATION attribute on the live database, behaves badly through a connection pooler, and a slot can be invalidated silently.
2. **Polling by `updated_at` plus an hourly full pass** (chosen). SELECT only, nothing on the live database to monitor or fill. Because state is reconciled from current rows, an intermediate state that was missed doesn't matter. At 363 users a full pass takes well under a second.
3. **Trigger outbox in Supabase**. Equally reliable, but adds more to a schema we don't own.

### Double spend protection
Locking the profile alone relies on the website's server honouring `is_blocked`. That server uses the service role, which the existing money triggers ignore. A database guard that applies to every role is the only protection that doesn't depend on code we don't control. The engineer approved adding it to the live schema.

### Balance move
1. **Lock in Supabase first, then credit idempotently** (chosen). A two step saga with a persisted `locked` state. The failure mode is that a user briefly can't spend on either side, never that they can spend on both.
2. **Credit first, then lock**. The failure mode is a window where both are spendable. Rejected.
3. **Two phase commit across databases**. Postgres supports prepared transactions, but Supavisor and the Supabase setup make it fragile, and the saga gives the same guarantee for this case.

### Opening balance contra account
`ngn_float` (chosen) represents the Paystack balance, which is where the legacy naira physically is. Adding an equity account would be more conventional bookkeeping but would leave the float understated against the real Paystack balance.

## Rationale

The saga plus idempotent journal gives exactly once crediting without distributed transactions, and its worst case (a stuck `locked` user) is visible, alerting, and fixed by the sweep. Polling plus a full pass keeps our access to the old system read only (apart from the lock), and the daily reconcile compares live Supabase balances for moved users, which is the one check that would reveal a double spend. Gating moves behind `LEGACY_MIGRATION_ENABLED` lets the sync run and be verified against real data for days before any balance moves.
