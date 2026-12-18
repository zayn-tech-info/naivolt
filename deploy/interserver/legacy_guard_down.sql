-- Removes the spec 0006 guard from the legacy Supabase database.
-- Only at retirement, or in an emergency: without it, a moved account's naira
-- is protected only by the website honouring is_blocked.
BEGIN;
DROP TRIGGER IF EXISTS naivolt_moved_profile_guard ON public.profiles;
DROP TRIGGER IF EXISTS naivolt_moved_withdrawal_guard ON public.withdrawals;
DROP FUNCTION IF EXISTS public.naivolt_moved_profile_guard();
DROP FUNCTION IF EXISTS public.naivolt_moved_withdrawal_guard();
COMMIT;
