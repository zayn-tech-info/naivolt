//! Spec 0006 against a Supabase-shaped legacy database in throwaway schemas,
//! with the real guard script installed. Needs `DATABASE_URL` (PostgreSQL).

use super::alerts::Severity;
use super::migrate::{self, Outcome};
use super::source::{LegacySource, LockOutcome};
use super::{sync, worker, Legacy, Timings};
use crate::config::{Config, Environment};
use crate::funding_provider::{AnyFundingProvider, StubFunding};
use crate::google_keys::GoogleKeys;
use crate::notify::{AnyNotifier, LogNotifier};
use crate::number_provider::{AnyNumberProvider, StubProvider};
use crate::payout_provider;
use crate::pricing::Rates;
use crate::signer::{AnyAddressProvider, LocalSigner};
use crate::state::AppState;
use crate::test_database::IsolatedDatabase;
use naivolt_auth::session::SessionKeys;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use sqlx::{Executor, PgPool};
use std::sync::Arc;
use uuid::Uuid;

const GUARD: &str = include_str!("../../../../../deploy/interserver/legacy_guard.sql");

struct World {
    database: IsolatedDatabase,
    state: AppState,
    legacy: Arc<Legacy>,
    auth: String,
    app: String,
}

impl World {
    async fn new(prefix: &str) -> Self {
        let database = IsolatedDatabase::new(prefix).await;
        let tag = Uuid::new_v4().simple().to_string();
        let auth = format!("legacy_auth_{tag}");
        let app = format!("legacy_app_{tag}");
        let pool = &database.pool;
        pool.execute(
            format!(
                "CREATE SCHEMA {auth};
                 CREATE SCHEMA {app};
                 CREATE TABLE {auth}.users (
                     id uuid PRIMARY KEY, email varchar(255), email_confirmed_at timestamptz,
                     created_at timestamptz DEFAULT now(), updated_at timestamptz DEFAULT now(),
                     deleted_at timestamptz);
                 CREATE TABLE {app}.profiles (
                     id uuid PRIMARY KEY REFERENCES {auth}.users(id), full_name text, email text,
                     phone text, username text, kyc_status text DEFAULT 'none',
                     naira_balance numeric(18,2) DEFAULT 0, is_blocked boolean NOT NULL DEFAULT false,
                     blocked_reason text, blocked_at timestamptz,
                     created_at timestamptz NOT NULL DEFAULT now(),
                     updated_at timestamptz NOT NULL DEFAULT now());
                 CREATE TABLE {app}.transactions (
                     id uuid PRIMARY KEY DEFAULT gen_random_uuid(), user_id uuid NOT NULL,
                     type text NOT NULL, title text NOT NULL DEFAULT 'x', sub_title text,
                     amount numeric(18,8) NOT NULL, currency text NOT NULL DEFAULT 'NGN',
                     status text NOT NULL DEFAULT 'completed', reference text NOT NULL DEFAULT 'ref',
                     metadata jsonb DEFAULT '{{}}', created_at timestamptz NOT NULL DEFAULT now(),
                     updated_at timestamptz DEFAULT now());
                 CREATE TABLE {app}.withdrawals (
                     id uuid PRIMARY KEY DEFAULT gen_random_uuid(), user_id uuid NOT NULL,
                     amount numeric NOT NULL DEFAULT 1, status text NOT NULL DEFAULT 'pending',
                     created_at timestamptz NOT NULL DEFAULT now());"
            )
            .as_str(),
        )
        .await
        .expect("legacy schemas");
        let guard = GUARD.replace("public.", &format!("{app}."));
        // The script's own BEGIN/COMMIT run as plain statements here.
        pool.execute(guard.as_str()).await.expect("guard installs");

        let source = LegacySource::with_pool(pool.clone(), &auth, &app).unwrap();
        let legacy = Arc::new(Legacy {
            source,
            enabled: true,
            only_emails: None,
            timings: Timings::default(),
        });
        let state = test_state(pool.clone(), legacy.clone());
        Self { database, state, legacy, auth, app }
    }

    fn pool(&self) -> &PgPool {
        &self.database.pool
    }

    async fn legacy_user(&self, email: &str, confirmed: bool, balance: Decimal) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(&format!(
            "INSERT INTO {}.users (id, email, email_confirmed_at) VALUES ($1, $2, $3)",
            self.auth
        ))
        .bind(id)
        .bind(email)
        .bind(confirmed.then(chrono::Utc::now))
        .execute(self.pool())
        .await
        .unwrap();
        sqlx::query(&format!(
            "INSERT INTO {}.profiles (id, full_name, naira_balance) VALUES ($1, 'Ada Obi', $2)",
            self.app
        ))
        .bind(id)
        .bind(balance)
        .execute(self.pool())
        .await
        .unwrap();
        id
    }

    async fn our_user(&self, legacy_id: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT user_id FROM legacy_accounts WHERE legacy_user_id = $1")
            .bind(legacy_id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn ngn_balance(&self, user_id: Uuid) -> Decimal {
        let raw: Option<Decimal> = sqlx::query_scalar(
            "SELECT balance FROM ledger_balances WHERE user_id = $1 AND kind = 'user_ngn'",
        )
        .bind(user_id)
        .fetch_optional(self.pool())
        .await
        .unwrap();
        -raw.unwrap_or_default()
    }

    async fn journals(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM ledger_journals WHERE kind = 'legacy_migration'")
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn state_of(&self, legacy_id: Uuid) -> String {
        sqlx::query_scalar("SELECT state::text FROM legacy_accounts WHERE legacy_user_id = $1")
            .bind(legacy_id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn alerts(&self, kind: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM legacy_alerts WHERE kind = $1")
            .bind(kind)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn finish(self) {
        let _ = self
            .pool()
            .execute(format!("DROP SCHEMA {} CASCADE; DROP SCHEMA {} CASCADE", self.app, self.auth).as_str())
            .await;
        self.database.cleanup().await;
    }
}

fn test_config() -> Config {
    Config {
        environment: Environment::Development,
        bind_addr: "127.0.0.1:0".into(),
        database_url: String::new(),
        jwt_secret: "01234567890123456789012345678901".into(),
        termii_api_key: None,
        termii_sender_id: "Naivolt".into(),
        resend_api_key: None,
        operations_alert_email: None,
        email_from: "test@example.test".into(),
        signer_url: None,
        dev_mnemonic: None,
        auto_approve_kyc: false,
        dev_otp_code: None,
        paystack_secret_key: None,
        google_client_id: None,
        fivesim_api_key: None,
        fivesim_currency: None,
        smspool_api_key: None,
        smspool_currency: None,
        smspool_base_url: "https://api.smspool.net".into(),
        activate_keys: Vec::new(),
        google_allowed_emails: Vec::new(),
        admin_emails: Vec::new(),
        web_app_url: "http://localhost".into(),
        numbers_margin: dec!(1.25),
        usd_ngn_mid: dec!(1600),
        spread_ngn_per_usd: dec!(20),
        cors_allowed_origins: vec!["http://localhost:5173".into()],
        trusted_proxy_loopback: false,
        rate_limits: crate::config::RateLimitQuotas::defaults(),
        operator_totp_key: None,
        admin_refund_cap_ngn: Decimal::from(100_000),
        numbers_min_price_fraction: Decimal::new(6, 1),
    }
}

fn test_state(pool: PgPool, legacy: Arc<Legacy>) -> AppState {
    let config = test_config();
    AppState {
        db: pool,
        keys: Arc::new(SessionKeys::from_secret(config.jwt_secret.as_bytes()).unwrap()),
        notifier: Arc::new(AnyNotifier::Log(LogNotifier)),
        addresses: Arc::new(AnyAddressProvider::Local(
            LocalSigner::from_mnemonic(crate::signer::tests::TEST_MNEMONIC).unwrap(),
        )),
        rates: Rates::new(&config),
        payouts: Arc::new(payout_provider::AnyPayoutProvider::Stub(payout_provider::StubProvider)),
        numbers: Arc::new(AnyNumberProvider::Stub(StubProvider).into()),
        funding: Arc::new(AnyFundingProvider::Stub(StubFunding)),
        google_keys: Arc::new(GoogleKeys::new()),
        google_client_id: None,
        dev_otp_code: None,
        auto_approve_kyc: false,
        google_allowed_emails: Arc::new(Vec::new()),
        admin_emails: Arc::new(Vec::new()),
        operations_alert_email: None,
        operator_totp_key: None,
        admin_refund_cap_ngn: Decimal::from(100_000),
        numbers_min_price_fraction: Decimal::new(6, 1),
        totp_lockouts: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        web_app_url: "http://localhost".into(),
        legacy: Some(legacy),
    }
}

#[tokio::test]
async fn syncs_then_moves_the_balance_exactly_once() {
    let w = World::new("legacy_move").await;
    let legacy_id = w.legacy_user(" Ada@Example.TEST ", true, dec!(1500)).await;
    sqlx::query(&format!(
        "INSERT INTO {}.transactions (user_id, type, amount) VALUES ($1, 'deposit', 2000), ($1, 'virtual_number', 500)",
        w.app
    ))
    .bind(legacy_id)
    .execute(w.pool())
    .await
    .unwrap();

    let stats = sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    assert_eq!((stats.users, stats.profiles, stats.transactions), (1, 1, 2));

    // AC-1, AC-2: one account, email normalised, identity verified like Supabase's.
    let user_id = w.our_user(legacy_id).await;
    let (email, verified): (String, bool) = sqlx::query_as(
        "SELECT subject, verified_at IS NOT NULL FROM identities WHERE user_id = $1 AND provider = 'email'",
    )
    .bind(user_id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    assert_eq!(email, "ada@example.test");
    assert!(verified);
    let wallets: i64 = sqlx::query_scalar("SELECT count(*) FROM wallets WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert!(wallets > 0, "a synced account gets wallets like any signup");

    // A second full pass changes nothing.
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let accounts: i64 = sqlx::query_scalar("SELECT count(*) FROM legacy_accounts").fetch_one(w.pool()).await.unwrap();
    assert_eq!(accounts, 1);

    // AC-3: the move.
    assert_eq!(migrate::on_sign_in(&w.state, user_id).await, Outcome::Migrated);
    assert_eq!(w.ngn_balance(user_id).await, dec!(1500));
    let (blocked, reason): (bool, Option<String>) = sqlx::query_as(&format!(
        "SELECT is_blocked, blocked_reason FROM {}.profiles WHERE id = $1",
        w.app
    ))
    .bind(legacy_id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    assert!(blocked);
    assert_eq!(reason.as_deref(), Some(super::MOVED_REASON));

    // AC-4: again, and again concurrently: still one journal.
    let (a, b) = tokio::join!(
        migrate::migrate(&w.state, &w.legacy, user_id),
        migrate::migrate(&w.state, &w.legacy, user_id)
    );
    assert_eq!((a.unwrap(), b.unwrap()), (Outcome::Migrated, Outcome::Migrated));
    assert_eq!(w.journals().await, 1);
    assert_eq!(w.ngn_balance(user_id).await, dec!(1500));

    w.finish().await;
}

#[tokio::test]
async fn concurrent_first_moves_credit_once() {
    let w = World::new("legacy_race").await;
    let legacy_id = w.legacy_user("race@example.test", true, dec!(700)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;

    let (a, b, c) = tokio::join!(
        migrate::migrate(&w.state, &w.legacy, user_id),
        migrate::migrate(&w.state, &w.legacy, user_id),
        migrate::migrate(&w.state, &w.legacy, user_id)
    );
    for outcome in [a, b, c] {
        assert_eq!(outcome.unwrap(), Outcome::Migrated);
    }
    assert_eq!(w.journals().await, 1);
    assert_eq!(w.ngn_balance(user_id).await, dec!(700));
    w.finish().await;
}

#[tokio::test]
async fn the_guard_refuses_every_spend_on_a_moved_account() {
    let w = World::new("legacy_guard").await;
    let legacy_id = w.legacy_user("guard@example.test", true, dec!(900)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;
    migrate::migrate(&w.state, &w.legacy, user_id).await.unwrap();

    let spend = sqlx::query(&format!("UPDATE {}.profiles SET naira_balance = naira_balance - 100 WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await;
    let err = spend.expect_err("a decrease on a moved profile must be refused").to_string();
    assert!(err.contains("moved to the new Naivolt app"), "{err}");

    let withdraw = sqlx::query(&format!("INSERT INTO {}.withdrawals (user_id) VALUES ($1)", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await;
    let err = withdraw.expect_err("a withdrawal on a moved profile must be refused").to_string();
    assert!(err.contains("withdraw from the new app"), "{err}");

    let unlock = sqlx::query(&format!("UPDATE {}.profiles SET is_blocked = false WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await;
    let err = unlock.expect_err("unlocking needs the break-glass setting").to_string();
    assert!(err.contains("cannot be unlocked"), "{err}");

    // Increases (late credits) are still allowed.
    sqlx::query(&format!("UPDATE {}.profiles SET naira_balance = naira_balance + 50 WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await
        .expect("a late credit may land");
    w.finish().await;
}

#[tokio::test]
async fn a_pending_withdrawal_defers_the_move_until_it_settles() {
    let w = World::new("legacy_defer").await;
    let legacy_id = w.legacy_user("defer@example.test", true, dec!(400)).await;
    let withdrawal: Uuid = sqlx::query_scalar(&format!(
        "INSERT INTO {}.withdrawals (user_id, status) VALUES ($1, 'processing') RETURNING id",
        w.app
    ))
    .bind(legacy_id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;

    assert_eq!(migrate::on_sign_in(&w.state, user_id).await, Outcome::Deferred);
    assert_eq!(w.state_of(legacy_id).await, "deferred");
    let blocked: bool = sqlx::query_scalar(&format!("SELECT is_blocked FROM {}.profiles WHERE id = $1", w.app))
        .bind(legacy_id)
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert!(!blocked, "a deferred user keeps using the old app");

    sqlx::query(&format!("UPDATE {}.withdrawals SET status = 'completed' WHERE id = $1", w.app))
        .bind(withdrawal)
        .execute(w.pool())
        .await
        .unwrap();
    sqlx::query(&format!("UPDATE {}.profiles SET naira_balance = 150 WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await
        .unwrap();
    assert_eq!(worker::sweep(&w.state, &w.legacy).await.unwrap(), 1);
    assert_eq!(w.state_of(legacy_id).await, "migrated");
    assert_eq!(w.ngn_balance(user_id).await, dec!(150));
    w.finish().await;
}

#[tokio::test]
async fn a_missing_profile_is_an_error_never_a_zero() {
    let w = World::new("legacy_missing").await;
    let legacy_id = w.legacy_user("missing@example.test", true, dec!(800)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;
    sqlx::query(&format!("DELETE FROM {}.profiles WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await
        .unwrap();

    assert!(migrate::migrate(&w.state, &w.legacy, user_id).await.is_err());
    assert_eq!(migrate::on_sign_in(&w.state, user_id).await, Outcome::Pending);
    assert_eq!(w.state_of(legacy_id).await, "synced");
    assert_eq!(w.journals().await, 0);
    w.finish().await;
}

#[tokio::test]
async fn a_zero_balance_moves_without_a_journal() {
    let w = World::new("legacy_zero").await;
    let legacy_id = w.legacy_user("zero@example.test", false, dec!(0)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;

    // An unconfirmed Supabase email stays unverified until proven here.
    let verified: bool = sqlx::query_scalar(
        "SELECT verified_at IS NOT NULL FROM identities WHERE user_id = $1 AND provider = 'email'",
    )
    .bind(user_id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    assert!(!verified);

    assert_eq!(migrate::migrate(&w.state, &w.legacy, user_id).await.unwrap(), Outcome::Migrated);
    assert_eq!(w.journals().await, 0);
    w.finish().await;
}

#[tokio::test]
async fn a_crash_after_the_supabase_lock_resumes_without_double_credit() {
    let w = World::new("legacy_crash").await;
    let legacy_id = w.legacy_user("crash@example.test", true, dec!(1200)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;

    // Supabase committed the lock; we died before recording it.
    let first = w.legacy.source.lock_profile(legacy_id).await.unwrap();
    assert!(matches!(first, LockOutcome::Locked { balance, .. } if balance == dec!(1200)));
    assert_eq!(w.state_of(legacy_id).await, "synced");

    assert_eq!(migrate::migrate(&w.state, &w.legacy, user_id).await.unwrap(), Outcome::Migrated);
    assert_eq!(w.ngn_balance(user_id).await, dec!(1200));
    assert_eq!(w.journals().await, 1);
    w.finish().await;
}

#[tokio::test]
async fn a_late_deposit_is_credited_once() {
    let w = World::new("legacy_late").await;
    let legacy_id = w.legacy_user("late@example.test", true, dec!(1000)).await;
    let pending: Uuid = sqlx::query_scalar(&format!(
        "INSERT INTO {}.transactions (user_id, type, amount, status, created_at)
         VALUES ($1, 'deposit', 250, 'pending', now() - interval '2 days') RETURNING id",
        w.app
    ))
    .bind(legacy_id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;
    migrate::migrate(&w.state, &w.legacy, user_id).await.unwrap();

    // The old checkout confirms after the move, as the website would record it.
    sqlx::query(&format!("UPDATE {}.transactions SET status = 'completed', updated_at = now() WHERE id = $1", w.app))
        .bind(pending)
        .execute(w.pool())
        .await
        .unwrap();
    sqlx::query(&format!("UPDATE {}.profiles SET naira_balance = naira_balance + 250, updated_at = now() WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await
        .unwrap();

    sync::poll(&w.state, &w.legacy.source).await.unwrap();
    sync::poll(&w.state, &w.legacy.source).await.unwrap();
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();

    assert_eq!(w.ngn_balance(user_id).await, dec!(1250));
    assert_eq!(w.journals().await, 2);
    assert_eq!(w.alerts("late_credit").await, 1);
    let credited: Decimal = sqlx::query_scalar("SELECT credited_total FROM legacy_accounts WHERE legacy_user_id = $1")
        .bind(legacy_id)
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(credited, dec!(1250));

    // The reconcile agrees with the books.
    worker::reconcile(&w.state, &w.legacy).await.unwrap();
    let critical: i64 = sqlx::query_scalar("SELECT count(*) FROM legacy_alerts WHERE severity = 'critical'")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(critical, 0);
    w.finish().await;
}

#[tokio::test]
async fn a_balance_that_falls_after_the_move_freezes_the_user() {
    let w = World::new("legacy_fall").await;
    let legacy_id = w.legacy_user("fall@example.test", true, dec!(600)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;
    migrate::migrate(&w.state, &w.legacy, user_id).await.unwrap();

    // Someone removed the guard and spent on the old side.
    w.pool()
        .execute(format!("DROP TRIGGER naivolt_moved_profile_guard ON {}.profiles", w.app).as_str())
        .await
        .unwrap();
    sqlx::query(&format!("UPDATE {}.profiles SET naira_balance = 100, updated_at = now() WHERE id = $1", w.app))
        .bind(legacy_id)
        .execute(w.pool())
        .await
        .unwrap();
    sync::poll(&w.state, &w.legacy.source).await.unwrap();

    let status: String = sqlx::query_scalar("SELECT status::text FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(status, "frozen");
    assert_eq!(w.alerts("moved_balance_fell").await, 1);

    // Frozen naira cannot leave our ledger either.
    let user_account: Uuid = sqlx::query_scalar(
        "SELECT id FROM ledger_accounts WHERE user_id = $1 AND kind = 'user_ngn'",
    )
    .bind(user_id)
    .fetch_one(w.pool())
    .await
    .unwrap();
    let journal: Uuid = sqlx::query_scalar(
        "INSERT INTO ledger_journals (kind, reference, idempotency_key) VALUES ('payout_reserve', 'x', 'x') RETURNING id",
    )
    .fetch_one(w.pool())
    .await
    .unwrap();
    let debit = sqlx::query("INSERT INTO ledger_entries (journal_id, account_id, asset, amount) VALUES ($1, $2, 'NGN', 100)")
        .bind(journal)
        .bind(user_account)
        .execute(w.pool())
        .await;
    let err = debit.expect_err("a frozen user's naira cannot leave").to_string();
    assert!(err.contains("account frozen"), "refused by the freeze, not something else: {err}");

    let _ = Severity::Info;
    w.finish().await;
}

#[tokio::test]
async fn an_email_owned_by_a_native_user_is_not_merged() {
    let w = World::new("legacy_collide").await;
    IsolatedDatabase::insert_funded_user(w.pool(), "taken@example.test", dec!(10)).await;
    let legacy_id = w.legacy_user("Taken@example.test", true, dec!(300)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();

    let synced: i64 = sqlx::query_scalar("SELECT count(*) FROM legacy_accounts WHERE legacy_user_id = $1")
        .bind(legacy_id)
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(synced, 0);
    assert_eq!(w.alerts("email_belongs_to_native_user").await, 1);
    w.finish().await;
}

#[tokio::test]
async fn moves_stay_off_until_enabled() {
    let w = World::new("legacy_off").await;
    let legacy_id = w.legacy_user("off@example.test", true, dec!(50)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let user_id = w.our_user(legacy_id).await;

    let off = Arc::new(Legacy {
        source: LegacySource::with_pool(w.pool().clone(), &w.auth, &w.app).unwrap(),
        enabled: false,
        only_emails: None,
        timings: Timings::default(),
    });
    let state = test_state(w.pool().clone(), off.clone());
    assert_eq!(migrate::on_sign_in(&state, user_id).await, Outcome::NotApplicable);
    assert_eq!(worker::sweep(&state, &off).await.unwrap(), 0);
    assert_eq!(w.state_of(legacy_id).await, "synced");
    w.finish().await;
}

#[tokio::test]
async fn the_allowlist_limits_moves_to_named_emails() {
    let w = World::new("legacy_only").await;
    let staff = w.legacy_user("Staff@example.test", true, dec!(20)).await;
    let other = w.legacy_user("other@example.test", true, dec!(30)).await;
    sync::full_pass(&w.state, &w.legacy.source).await.unwrap();
    let only = Arc::new(Legacy {
        source: LegacySource::with_pool(w.pool().clone(), &w.auth, &w.app).unwrap(),
        enabled: true,
        only_emails: Some(vec!["staff@example.test".into()]),
        timings: Timings::default(),
    });
    let state = test_state(w.pool().clone(), only.clone());

    assert_eq!(migrate::on_sign_in(&state, w.our_user(other).await).await, Outcome::NotApplicable);
    assert_eq!(w.state_of(other).await, "synced");
    assert_eq!(migrate::on_sign_in(&state, w.our_user(staff).await).await, Outcome::Migrated);
    assert_eq!(w.ngn_balance(w.our_user(staff).await).await, dec!(20));
    w.finish().await;
}
