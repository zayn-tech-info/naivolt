-- Spec 0006 guard, installed in the LEGACY Supabase database (not ours).
--
-- Once a profile is locked for the move (is_blocked with the exact reason
-- below), its naira can never leave Supabase again: not through the website's
-- server (service_role), not through a dashboard edit, not through any role.
-- That is what makes "the balance lives in exactly one system" hold even if
-- the website ignores is_blocked.
--
-- Install:  psql "$SUPABASE_ADMIN_URL" -f legacy_guard.sql
-- Remove:   psql "$SUPABASE_ADMIN_URL" -f legacy_guard_down.sql
--
-- Break glass (unlock one profile that was NOT credited on our side):
--   BEGIN; SET LOCAL naivolt.allow_unlock = 'on';
--   UPDATE public.profiles SET is_blocked = false, blocked_reason = NULL WHERE id = '...';
--   COMMIT;

BEGIN;

CREATE OR REPLACE FUNCTION public.naivolt_moved_profile_guard() RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, public
AS $$
BEGIN
    IF OLD.is_blocked AND OLD.blocked_reason = 'Moved to the new Naivolt app' THEN
        IF coalesce(NEW.naira_balance, 0) < coalesce(OLD.naira_balance, 0) THEN
            RAISE EXCEPTION 'This account has moved to the new Naivolt app; its balance cannot be spent here.'
                USING ERRCODE = 'P0001';
        END IF;
        IF (NOT NEW.is_blocked OR NEW.blocked_reason IS DISTINCT FROM OLD.blocked_reason)
           AND coalesce(current_setting('naivolt.allow_unlock', true), '') <> 'on' THEN
            RAISE EXCEPTION 'This account has moved to the new Naivolt app and cannot be unlocked here.'
                USING ERRCODE = 'P0001';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS naivolt_moved_profile_guard ON public.profiles;
CREATE TRIGGER naivolt_moved_profile_guard
    BEFORE UPDATE ON public.profiles
    FOR EACH ROW EXECUTE FUNCTION public.naivolt_moved_profile_guard();

-- SECURITY DEFINER so the profile lookup is never hidden by the inserting
-- role's row level security.
CREATE OR REPLACE FUNCTION public.naivolt_moved_withdrawal_guard() RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM public.profiles
         WHERE id = NEW.user_id
           AND is_blocked
           AND blocked_reason = 'Moved to the new Naivolt app'
    ) THEN
        RAISE EXCEPTION 'This account has moved to the new Naivolt app; withdraw from the new app.'
            USING ERRCODE = 'P0001';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS naivolt_moved_withdrawal_guard ON public.withdrawals;
CREATE TRIGGER naivolt_moved_withdrawal_guard
    BEFORE INSERT ON public.withdrawals
    FOR EACH ROW EXECUTE FUNCTION public.naivolt_moved_withdrawal_guard();

COMMIT;
