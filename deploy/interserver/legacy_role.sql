-- Spec 0006: the role our API uses on the LEGACY Supabase database.
-- Read access to what the sync mirrors, and UPDATE on the three lock columns
-- of profiles. Nothing else: it cannot touch balances, auth secrets or any
-- other table.
--
-- Run as supabase_admin, passing the password without echoing it:
--   psql "$SUPABASE_ADMIN_URL" -v pw="$NAIVOLT_SYNC_PASSWORD" -f legacy_role.sql

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'naivolt_sync') THEN
        CREATE ROLE naivolt_sync LOGIN;
    END IF;
END
$$;

ALTER ROLE naivolt_sync WITH LOGIN PASSWORD :'pw' BYPASSRLS
    CONNECTION LIMIT 6;
-- Reads must never be silently filtered by row level security: a hidden
-- profile would look like a missing one, which the move treats as an error,
-- but a hidden transaction would simply never be mirrored.

GRANT USAGE ON SCHEMA auth, public TO naivolt_sync;
GRANT SELECT (id, email, email_confirmed_at, created_at, updated_at, deleted_at)
    ON auth.users TO naivolt_sync;
GRANT SELECT ON public.profiles, public.transactions, public.withdrawals TO naivolt_sync;
GRANT UPDATE (is_blocked, blocked_reason, blocked_at) ON public.profiles TO naivolt_sync;

ALTER ROLE naivolt_sync SET statement_timeout = '5s';
ALTER ROLE naivolt_sync SET lock_timeout = '3s';
