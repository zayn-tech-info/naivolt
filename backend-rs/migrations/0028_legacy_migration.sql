-- Spec 0006: users moving in from the legacy Supabase app.
--
-- Supabase stays the owner of a user's naira until the move locks it there.
-- These tables mirror what we need from it, record each user's move, and keep
-- their old transactions as read-only history.

CREATE TYPE legacy_state AS ENUM ('synced', 'deferred', 'locked', 'migrated');

CREATE TABLE legacy_accounts (
    legacy_user_id     UUID PRIMARY KEY,
    user_id            UUID NOT NULL UNIQUE REFERENCES users(id),
    -- Lowercased and trimmed, the same normalisation as an email identity subject.
    email              TEXT NOT NULL UNIQUE,
    email_confirmed    BOOLEAN NOT NULL DEFAULT false,
    full_name          TEXT,
    phone              TEXT,
    username           TEXT,
    kyc_status         TEXT,
    legacy_created_at  TIMESTAMPTZ,
    legacy_updated_at  TIMESTAMPTZ,
    deleted_in_legacy  BOOLEAN NOT NULL DEFAULT false,
    profile            JSONB NOT NULL DEFAULT '{}',
    state              legacy_state NOT NULL DEFAULT 'synced',
    defer_reason       TEXT,
    locked_at          TIMESTAMPTZ,
    -- The Supabase balance read under row lock at the moment of the move.
    balance_snapshot   NUMERIC(18,2),
    -- The Supabase balance as of the last sync pass; a fall below it on a moved
    -- account is the signature of a double spend.
    last_seen_balance  NUMERIC(18,2),
    credited_total     NUMERIC(18,2) NOT NULL DEFAULT 0,
    opening_journal_id UUID REFERENCES ledger_journals(id),
    migrated_at        TIMESTAMPTZ,
    synced_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT legacy_email_normalised CHECK (email = lower(btrim(email))),
    CONSTRAINT legacy_locked_has_snapshot CHECK (
        state NOT IN ('locked', 'migrated')
        OR (balance_snapshot IS NOT NULL AND locked_at IS NOT NULL)
    ),
    CONSTRAINT legacy_migrated_has_time CHECK (state <> 'migrated' OR migrated_at IS NOT NULL),
    CONSTRAINT legacy_credited_non_negative CHECK (credited_total >= 0)
);

CREATE INDEX legacy_accounts_state ON legacy_accounts (state, updated_at DESC);

CREATE TABLE legacy_transactions (
    legacy_id       UUID PRIMARY KEY,
    legacy_user_id  UUID NOT NULL REFERENCES legacy_accounts(legacy_user_id),
    user_id         UUID NOT NULL REFERENCES users(id),
    type            TEXT NOT NULL,
    title           TEXT,
    sub_title       TEXT,
    status          TEXT NOT NULL,
    amount          NUMERIC(18,8) NOT NULL,
    currency        TEXT NOT NULL DEFAULT 'NGN',
    direction       TEXT NOT NULL CHECK (direction IN ('in', 'out')),
    reference       TEXT,
    created_at      TIMESTAMPTZ NOT NULL,
    updated_at      TIMESTAMPTZ,
    -- Set when this row was credited as a late credit after the move.
    late_journal_id UUID REFERENCES ledger_journals(id),
    raw             JSONB NOT NULL DEFAULT '{}'
);

CREATE INDEX legacy_transactions_user ON legacy_transactions (user_id, created_at DESC);

CREATE TABLE legacy_sync_cursor (
    source                 TEXT PRIMARY KEY CHECK (source IN ('auth_users', 'profiles', 'transactions')),
    watermark              TIMESTAMPTZ,
    last_run_at            TIMESTAMPTZ,
    last_full_reconcile_at TIMESTAMPTZ
);

INSERT INTO legacy_sync_cursor (source) VALUES ('auth_users'), ('profiles'), ('transactions');

CREATE TABLE legacy_alerts (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    dedupe_key     TEXT NOT NULL UNIQUE,
    severity       TEXT NOT NULL CHECK (severity IN ('info', 'critical')),
    kind           TEXT NOT NULL,
    legacy_user_id UUID,
    detail         JSONB NOT NULL DEFAULT '{}',
    notified_at    TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    resolved_at    TIMESTAMPTZ,
    resolved_by    TEXT
);

CREATE INDEX legacy_alerts_open ON legacy_alerts (created_at DESC) WHERE resolved_at IS NULL;

-- A frozen user's naira can come in but never go out. Liabilities are stored
-- negative, so a positive entry on user_ngn is money leaving the user. This is
-- enforced here rather than per route so no spend path can forget it.
CREATE FUNCTION refuse_frozen_user_debit() RETURNS trigger AS $$
BEGIN
    IF NEW.amount > 0 AND EXISTS (
        SELECT 1
          FROM ledger_accounts a
          JOIN users u ON u.id = a.user_id
         WHERE a.id = NEW.account_id
           AND a.kind = 'user_ngn'
           AND u.status = 'frozen'
    ) THEN
        RAISE EXCEPTION 'account frozen: naira cannot leave this account'
            USING ERRCODE = 'P0001';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER refuse_frozen_user_debit
    BEFORE INSERT ON ledger_entries
    FOR EACH ROW EXECUTE FUNCTION refuse_frozen_user_debit();
