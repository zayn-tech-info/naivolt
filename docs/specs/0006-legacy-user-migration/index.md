# 0006. Legacy user migration from Supabase

**Date**: 2026-12-12
**Status**: In Progress

## Summary

The live Naivolt website runs on a self hosted Supabase with 363 users and ₦52,174 in naira balances. This spec moves those users into our Rust backend without a big bang. Accounts sync from Supabase into our database every 30 seconds. Each user's balance moves exactly once, the first time they sign into the new app, and their old account is locked in the same step. A small guard inside the old database refuses any spend on a locked account, so no naira can be spent in both systems. Old transactions come along as read only history.

## Requirements

**User stories**:
- As an existing website user, I want to sign into the new app with my email and find my balance and history there, without resetting anything.
- As an operator, I want to see who has moved, with what balance, and be alerted when anything disagrees.
- As the business, I want each naira to live in exactly one system at any moment.

**Acceptance criteria**:
- **AC-1**: Every Supabase `auth.users` row with an email has a matching `users` row and an `email` identity in our database within 60 seconds of being created or changed. A restart of the sync loses nothing and duplicates nothing. Rows with no email, and a second row whose email differs only by case, are skipped with an alert.
- **AC-2**: A synced user who signs in with an email code lands on the synced account, whether or not their Supabase email was confirmed. After that first code sign in the identity is marked verified, so Google sign in with the same address then links to it too.
- **AC-3**: On a successful sign in (email code or Google) of a synced user in state `synced` or `deferred`, the move runs before the response returns (time limit 3 s). In one Supabase transaction the profile row is read `FOR UPDATE` (exactly one row, else error), its `naira_balance` is taken as the snapshot, and it is set `is_blocked = true` with a reason. The same amount is then credited to the user's `user_ngn` ledger account by one journal. The response carries `migration: "migrated"` and the next `GET /portfolio` shows the balance.
- **AC-4**: Exactly once. A crash between lock and credit is completed by the sweep (journal key `legacy-open:<legacy_user_id>`). Two concurrent sign ins credit once.
- **AC-5**: A user with a Supabase withdrawal in `pending` or `processing`, or a Supabase `deposit` transaction in `pending` created within the last 24 h, is not moved. The state becomes `deferred` with the reason, sign in still succeeds with `migration: "deferred"`, and the sweep retries every 10 minutes.
- **AC-6**: A user whose snapshot balance is exactly ₦0 (read from an existing row) is locked and marked `migrated` with no journal. A missing or unreadable row is an error: no state change, plus an alert.
- **AC-7**: Once locked, a balance can only change in Supabase upward. The guard trigger rejects any decrease of `naira_balance`, and any new `withdrawals` row, for a blocked profile. A late increase (for example an old card checkout confirming late) is credited once, keyed by the Supabase transaction that caused it (`legacy-late:<legacy_transaction_id>`), and raises an info alert. A decrease that somehow happens raises a critical alert and sets our `users.status = 'frozen'` for that user until an operator resolves it.
- **AC-8**: The user's Supabase `transactions` appear in `GET /activity` as `kind: "legacy"` items, read only, newest first, merged with current activity, each with a `direction` of `in` or `out`. They never affect a ledger balance.
- **AC-9**: Admins see a migration page: counts per state, total snapshot vs total credited, open alerts, sync lag, last full reconcile. A daily reconcile checks for every migrated user that the journals equal snapshot plus late credits, and that the live Supabase balance equals our last seen balance. Any mismatch raises an alert.
- **AC-10**: An admin with an operator session can retry a `deferred` user or a user `locked` for over 10 minutes (the same function the sweep runs). No endpoint can unlock a Supabase profile or post a migration journal by hand.

## Decision

**Chosen option**: Polling sync plus a lock then credit move on sign in, protected by a guard trigger in Supabase (see rationale.md).

Our backend reads Supabase with plain SELECTs. It writes to Supabase in exactly two places: the lock (three columns on `profiles`) and the one time install of the guard trigger.

## Feature design

**Topology**:
- The sync, sweep and reconcile run as a background task inside the API process (`legacy::worker`, like the funding reconciler), under a Postgres advisory lock so only one process runs them. The API runs the move inline at sign in. Both use the one `legacy` module, so there is one implementation. (The first draft named a separate `legacy-sync` binary. Running in process shares wallet derivation and account creation with sign up for free, with one less service to deploy.)
- Account creation is shared: `auth_routes::create_account` serves both sign up and the sync, so a synced account gets wallets exactly like a sign up.
- Supabase access uses a dedicated role `naivolt_sync`, connected through Supavisor at `127.0.0.1:5432` in session mode. Grants: SELECT on `auth.users(id, email, email_confirmed_at, created_at, updated_at, deleted_at)`, SELECT on `public.profiles`, `public.transactions`, `public.withdrawals`, UPDATE on `public.profiles(is_blocked, blocked_reason, blocked_at)`, and `BYPASSRLS` (reads must never be silently filtered). Every statement runs with `statement_timeout = 5s` and `lock_timeout = 3s`.
- Only one sweep runs at a time: it takes `pg_try_advisory_lock(hashtext('legacy-sweep'))` in our database.

**Supabase guard** (installed once from `deploy/interserver/legacy_guard.sql`, removed by `legacy_guard_down.sql`):
- `BEFORE UPDATE ON public.profiles`: if `OLD.is_blocked AND OLD.blocked_reason = 'Moved to the new Naivolt app'` and `NEW.naira_balance < OLD.naira_balance`, then raise. Also raise if such a row's `is_blocked` is set back to false by any role other than `supabase_admin`.
- `BEFORE INSERT ON public.withdrawals`: raise if the profile is blocked with that reason.
- Applies to every role, including `service_role`, which the website's server uses.

**Data model** (migration `0028_legacy_migration.sql`):

| Table | Columns | Notes |
|---|---|---|
| `legacy_accounts` | `legacy_user_id uuid PK`, `user_id uuid NOT NULL UNIQUE → users`, `email text NOT NULL` (lowercase), `email_confirmed bool NOT NULL`, `full_name`, `phone`, `username`, `kyc_status`, `legacy_created_at`, `legacy_updated_at`, `deleted_in_legacy bool NOT NULL DEFAULT false`, `profile jsonb`, `state legacy_state NOT NULL DEFAULT 'synced'`, `defer_reason text`, `locked_at`, `balance_snapshot numeric(18,2)`, `last_seen_balance numeric(18,2)`, `credited_total numeric(18,2) NOT NULL DEFAULT 0`, `opening_journal_id uuid → ledger_journals`, `migrated_at`, `synced_at`, `updated_at` | One per Supabase user |
| `legacy_transactions` | `legacy_id uuid PK`, `legacy_user_id → legacy_accounts`, `user_id → users`, `type`, `title`, `sub_title`, `status`, `amount numeric(18,8)`, `currency`, `direction text CHECK in ('in','out')`, `reference`, `created_at`, `updated_at`, `late_journal_id uuid → ledger_journals NULL`, `raw jsonb` | Index `(user_id, created_at desc)` |
| `legacy_sync_cursor` | `source text PK` (`auth_users`, `profiles`, `transactions`), `watermark timestamptz`, `last_run_at`, `last_full_reconcile_at` | |
| `legacy_alerts` | `id uuid PK`, `dedupe_key text UNIQUE`, `severity text CHECK in ('info','critical')`, `kind text`, `legacy_user_id uuid NULL`, `detail jsonb`, `created_at`, `resolved_at`, `resolved_by` | Emailed to `OPERATIONS_ALERT_EMAIL` when set |

`legacy_state` enum. Transitions: `synced → deferred`, `deferred → synced`, `synced or deferred → locked`, `locked → migrated`.

New `JournalKind::LegacyMigration` (`as_str = "legacy_migration"`). `ledger_journals.kind` is plain text, so no DB change is needed. Opening and late credit entries: debit `ngn_float` (+amount), credit `user_ngn` (−amount). The legacy naira physically sits in the same Paystack balance, so the float rises by money that was already there. Ops must read our `ngn_float` as covering legacy money from day one.

**Direction mapping** (Supabase `transactions.type`, all amounts stored positive): `in` = `deposit`, `refund`, `gift_card`, `crypto_swap`. `out` = `withdrawal`, `virtual_number`, `boost`. An unknown type is stored with direction `out` and raises an info alert.

**Sync rules**:
- Every 30 s, per source, read rows with `updated_at > watermark - 5 s` (overlap absorbs clock and commit skew) ordered by `updated_at`, in batches of 500. Upsert by Supabase id, then advance the watermark. Every hour, and on first start, run a full pass over all rows. The full pass also marks rows missing in Supabase as `deleted_in_legacy`.
- `auth.users`, no account yet: lowercase and trim the email. If another legacy account already has it, alert and skip. If a native (non legacy) user already has that email, alert and skip (manual resolution runbook). Otherwise create the user through the shared function with identity `(email, subject = email, verified_at = email_confirmed_at)`, using its own INSERT, not `attach_identity`.
- `auth.users`, account exists: refresh `email_confirmed`. An email change on a `synced` account updates `users.email` and the identity. On any other state it raises an alert only. `deleted_at` set or row gone: mark `deleted_in_legacy`, plus an alert if the balance is above 0 and the state is not `migrated`.
- `profiles`: refresh profile fields and `last_seen_balance`. `users.display_name` is filled from `full_name` only when ours is null.
- `transactions`: upsert `legacy_transactions`. For a `locked` or `migrated` user, a row with `type in ('deposit','refund')`, `status = 'completed'`, `created_at > locked_at` and no `late_journal_id` is a late credit: post a journal with key `legacy-late:<legacy_id>`, set `late_journal_id`, add to `credited_total`, alert (info).
- Decrease check: for a `locked` or `migrated` user, the Supabase `naira_balance` falling below `last_seen_balance` raises a critical alert and freezes the user.

**Move step** (`legacy::migrate(user_id)`, called after identity resolution in `verify_otp` and Google sign in for every resolution, after the sign in transaction commits, awaited with a 3 s limit; also called by the sweep and admin retry):
1. Our DB, in a transaction: lock the `legacy_accounts` row `FOR UPDATE`. No row, or state `migrated`: return.
2. State `synced` or `deferred`, in a Supabase transaction:
   - AC-5 checks. If deferred: set `deferred`, store the reason, return.
   - `SELECT naira_balance FROM profiles WHERE id = $1 FOR UPDATE`. Exactly one row is required, else error.
   - `UPDATE profiles SET is_blocked = true, blocked_reason = 'Moved to the new Naivolt app', blocked_at = now()`, then commit.
   - Our DB: set `locked`, `balance_snapshot`, `last_seen_balance`, `locked_at`, then commit.
3. State `locked`: in one transaction on our DB, post the journal (skipped for ₦0), set `migrated`, `credited_total`, `opening_journal_id`, `migrated_at`.
4. On first successful email code sign in of a legacy user, set that identity's `verified_at` if it was null.
5. Errors and timeouts never fail sign in. They return `migration: "pending"`, and the sweep finishes the move.

**API surface**:

| Endpoint | Method | Key outputs | Auth | Errors |
|---|---|---|---|---|
| `/auth/otp/verify`, `/auth/google` | POST | `SessionResponse` plus `migration: null \| "migrated" \| "deferred" \| "pending"` | none | unchanged |
| `/activity` | GET | items gain `kind: "legacy"` and a `direction` field (`in`/`out`, also set on deposit = in, payout = out) | bearer | unchanged |
| `/activity/:id` | GET | legacy detail: type, title, sub_title, reference, status, amount, currency, direction, created_at. Looked up after deposits and payouts (uuids, no clash) | bearer | 404 when not owner |
| `/admin/legacy/overview` | GET | `counts{synced,deferred,locked,migrated}`, `snapshot_total`, `credited_total`, `open_alerts{info,critical}`, `sync_lag_s`, `last_full_reconcile_at` | admin | 404 non admin |
| `/admin/legacy/users` | GET `?state=&q=&cursor=` | 50 per page, newest `updated_at` first: email, state, balance_snapshot, credited_total, last_seen_balance, defer_reason, locked_at, migrated_at | admin | 404 |
| `/admin/legacy/alerts` | GET `?open=true` | alerts, newest first | admin | 404 |
| `/admin/legacy/alerts/:id/resolve` | POST | resolved alert | admin plus operator session | 404 |
| `/admin/legacy/users/:legacy_user_id/retry` | POST | new state | admin plus operator session | 404, 409 when `migrated` or `locked` under 10 minutes |

**Value sourcing**:

| Action | Value | Source |
|---|---|---|
| Move | amount credited | `profiles.naira_balance` read `FOR UPDATE` in the lock transaction |
| Move | deferred or not | Supabase `withdrawals.status in ('pending','processing')`, plus `transactions` deposits `pending` under 24 h |
| Sync | identity verified_at | `auth.users.email_confirmed_at`, then set on first code sign in |
| Sync | display name | `profiles.full_name` when ours is null |
| Late credit | amount | the qualifying `legacy_transactions.amount` |
| Activity | direction | type mapping above |
| Admin overview | sync lag | `now() - min(legacy_sync_cursor.last_run_at)` |
| Reconcile | live balance | Supabase `profiles.naira_balance` vs `legacy_accounts.last_seen_balance` |

**Key invariants**:
- Never credited before locked. Guard trigger: a moved profile's Supabase balance never decreases.
- One opening journal per legacy user. One late journal per Supabase transaction.
- `credited_total` = the sum of that user's `legacy_migration` journals = snapshot plus late credits.

**Security model**: `naivolt_sync`'s password lives only in `/opt/naivolt/api.env` (mode 640, group `naivolt`). Admin endpoints use `authorise`. Mutations use `require_operator`.

**Configuration required**:
- `LEGACY_DATABASE_URL`: the Supabase connection as `naivolt_sync` (API and sync).
- `LEGACY_MIGRATION_ENABLED`: default `false`. When false, sign in never moves anyone (sync still runs).
- `LEGACY_POLL_SECONDS` (30), `LEGACY_FULL_RECONCILE_MINUTES` (60), `LEGACY_SWEEP_MINUTES` (10).

**Critical test scenarios**:
- Sync a new Supabase user, sign in by email code: same user id, balance moved, profile blocked (AC-1, AC-2, AC-3).
- Unconfirmed email: code sign in works, then Google links (AC-2).
- Kill the process between lock and credit: the sweep credits once (AC-4). Parallel sign ins: one journal (AC-4).
- Pending withdrawal: deferred, moved after it completes (AC-5).
- RLS-hidden or missing profile: error, no state change (AC-6).
- Service role decrease on a moved profile: rejected by the guard (AC-7).
- Late completed deposit after lock: one journal, replay adds nothing (AC-7).
- Forced decrease (guard dropped in test): critical alert plus user frozen (AC-7).
- Restart mid batch: counts match the full pass (AC-1). Non admin on `/admin/legacy/*`: 404 (AC-10).

## Build plan

Tracer bullet: one user end to end first, then thicken.

1. Migration `0028_legacy_migration.sql`, `JournalKind::LegacyMigration`, extract shared `create_user`. Satisfies AC-3, AC-4.
2. `api::legacy`: Supabase client (timeouts), mapping, upserts, the move function, full pass. Satisfies AC-1, AC-2, AC-6.
3. Sign in hook (both paths), `migration` field, verify on first code sign in, flag gate. Satisfies AC-2, AC-3, AC-4, AC-5.
4. Incremental poll, sweep with advisory lock, late credit, decrease check, alerts. Satisfies AC-1, AC-4, AC-5, AC-7.
5. Guard trigger SQL (up and down) plus tests against a Supabase shaped schema. Satisfies AC-7.
6. Activity legacy source plus `direction`. Satisfies AC-8.
7. Admin endpoints, daily reconcile, admin console page. Satisfies AC-9, AC-10.
8. Runbook `deploy/interserver/LEGACY.md`: create the role, install the guard, deploy, run the sync with moves off, verify counts, test with one staff account, then enable. Each live database step waits for an explicit go ahead.

## Consequences

- Our backend depends on Supabase until the last user moves. A Supabase outage blocks moves, never sign in.
- One trigger pair lives in the live Supabase schema until retirement (removable with `legacy_guard_down.sql`).
- `RESEND_API_KEY` must be set before enabling moves, otherwise codes don't arrive.
- The Paystack webhook stays with the website until retirement. No user has a dedicated account, so no deposit routing changes.
- `ngn_float` includes legacy money from the first move.

## Follow-up

- Retirement runbook (announce, move the rest, final backup, stop Supabase) as its own spec.
- Break glass runbook: manual unblock on Supabase only when no journal exists for that user.
- Manual resolution runbook for email collisions with native users.

## Rationale

See [rationale.md](rationale.md).
