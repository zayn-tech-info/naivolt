# Moving users off the legacy Supabase app (spec 0006)

The InterServer host (162.35.32.134) runs both systems: the live Supabase stack
the naivolt.com website uses (`/opt/supabase`), and our API (`/opt/naivolt`).
This is the order to switch the migration on. **Every step marked LIVE changes
the production Supabase database. Do it only with an explicit go-ahead.**

Design, invariants and tests: `docs/specs/0006-legacy-user-migration/`.

## 0. Before anything

- A fresh Supabase backup exists: `/opt/supabase/backup-daily.sh` (it also runs
  nightly at 03:15 UTC). Note the folder name.
- Our API is deployed with migration `0028` applied (`journalctl -u naivolt-api`
  shows it listening).

## 1. LIVE: create the read-mostly role

```sh
ssh root@162.35.32.134
umask 077; openssl rand -hex 24 > /root/naivolt_sync.pw
docker exec -i supabase-db psql -U supabase_admin -d postgres \
  -v pw="$(cat /root/naivolt_sync.pw)" < legacy_role.sql
```

Check it can read and nothing more:

```sh
docker exec supabase-db psql -U supabase_admin -d postgres -c "\dp public.profiles"
```

## 2. LIVE: install the guard

```sh
docker exec -i supabase-db psql -U supabase_admin -d postgres < legacy_guard.sql
```

It only affects profiles locked with the exact reason
`Moved to the new Naivolt app`. Today no profile has that reason, so the
website behaves exactly as before. Remove with `legacy_guard_down.sql`.

## 3. Sync with moves OFF

Append to `/opt/naivolt/api.env` (through the pooler, session mode):

```
LEGACY_DATABASE_URL=postgres://naivolt_sync.your-tenant-id:<pw>@127.0.0.1:5432/postgres
LEGACY_MIGRATION_ENABLED=false
```

`systemctl restart naivolt-api`. Within a minute the log shows
`legacy full pass done`. Then check:

- Admin console → Migration: "Sync only, moves off". The count roughly matches
  `select count(*) from auth.users where email is not null`.
- Open alerts: expected ones are `no_email` (if any). Investigate any
  `email_belongs_to_native_user` before going on.
- Leave it running for a day. The admin page's "Last full check" moves hourly.

## 4. One staff account first

`RESEND_API_KEY` must be set (otherwise sign-in codes are only logged).

1. Pick a staff member with a legacy account and a small balance.
2. Set `LEGACY_MIGRATION_ENABLED=true`, restart.
3. They sign into the new app with their email code.
4. Check:
   - The new app shows their balance.
   - On the website, their account is blocked with the moved message.
   - Admin → Migration shows them as Moved, with the credited amount equal to
     their old balance.
5. Have them try to spend on the website. It must be refused.

Then it is on for everyone, at their own pace.

## Daily

- Admin → Migration: no critical alerts, sync lag under two minutes.
- The reconcile runs once a day per API process start. A
  `moved_balance_below_credited` or `withdrawal_after_move` alert means stop and
  look: the user is frozen automatically (their naira can't leave our ledger).

## Break glass

**Unlock one profile on Supabase.** Only when NO `legacy_migration` journal
exists for that user (`select * from legacy_accounts where legacy_user_id = …`
shows `credited_total = 0` and state not `migrated`):

```sql
BEGIN; SET LOCAL naivolt.allow_unlock = 'on';
UPDATE public.profiles SET is_blocked = false, blocked_reason = NULL, blocked_at = NULL WHERE id = '…';
COMMIT;
```

Then set our `legacy_accounts.state` back to `synced`.

**Unfreeze a user** after investigating:
`update users set status = 'active' where id = '…';` and resolve the alert.

**Email belongs to a native user** (`email_belongs_to_native_user`): the person
signed up in the new app before their legacy account synced. Decide with them
which account to keep. Never merge by hand without moving the legacy balance
through the normal path.

**Stop everything.** Remove `LEGACY_DATABASE_URL` and restart: the sync stops,
nothing moves. The guard stays in Supabase and keeps moved accounts safe.
