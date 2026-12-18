//! Reads from, and the one write to, the legacy Supabase database.
//!
//! Everything here is a plain SELECT except [`LegacySource::lock_profile`]. The
//! role this connects as (`naivolt_sync`) is granted exactly that: read on the
//! tables below, and UPDATE on the three lock columns of `profiles`.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Executor, FromRow, PgPool};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

pub const BATCH: i64 = 500;

/// A connection to the legacy database. Schema names are parameters so tests
/// can stand up a Supabase-shaped copy in throwaway schemas; production uses
/// `auth` and `public`.
pub struct LegacySource {
    pub pool: PgPool,
    auth: String,
    app: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct LegacyUser {
    pub id: Uuid,
    pub email: Option<String>,
    pub email_confirmed_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct LegacyProfile {
    pub id: Uuid,
    pub full_name: Option<String>,
    pub phone: Option<String>,
    pub username: Option<String>,
    pub kyc_status: Option<String>,
    pub naira_balance: Option<Decimal>,
    pub is_blocked: bool,
    pub blocked_reason: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub profile: serde_json::Value,
}

#[derive(Debug, Clone, FromRow)]
pub struct LegacyTransaction {
    pub id: Uuid,
    pub user_id: Uuid,
    #[sqlx(rename = "type")]
    pub kind: String,
    pub title: Option<String>,
    pub sub_title: Option<String>,
    pub status: String,
    pub amount: Decimal,
    pub currency: String,
    pub reference: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, FromRow)]
pub struct LegacyWithdrawal {
    pub id: Uuid,
    pub user_id: Uuid,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

/// The result of trying to lock a profile for the move.
#[derive(Debug, Clone, PartialEq)]
pub enum LockOutcome {
    /// Locked (now or by an earlier attempt). `balance` was read under the row
    /// lock at `read_at`, the database clock *after* the lock was acquired.
    Locked { balance: Decimal, read_at: DateTime<Utc> },
    /// Not moved yet, for this reason. Nothing was written.
    Deferred(String),
}

/// A keyset position: rows strictly after `(updated_at, id)`.
#[derive(Debug, Clone, Copy)]
pub struct After {
    pub updated_at: DateTime<Utc>,
    pub id: Uuid,
}

impl LegacySource {
    pub async fn connect(url: &str, auth_schema: &str, app_schema: &str) -> Result<Self> {
        let options = PgConnectOptions::from_str(url).context("LEGACY_DATABASE_URL is not a valid URL")?;
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(|conn, _| {
                Box::pin(async move {
                    // A slow or wedged Supabase must never hold sign-in or a
                    // row lock open: fail fast, and the sweep tries again.
                    conn.execute("SET statement_timeout = '5s'; SET lock_timeout = '3s'")
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options)
            .await?;
        Self::with_pool(pool, auth_schema, app_schema)
    }

    pub fn with_pool(pool: PgPool, auth_schema: &str, app_schema: &str) -> Result<Self> {
        for schema in [auth_schema, app_schema] {
            if schema.is_empty() || !schema.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                bail!("invalid legacy schema name {schema:?}");
            }
        }
        Ok(Self { pool, auth: auth_schema.to_owned(), app: app_schema.to_owned() })
    }

    /// Users changed after `after`, oldest first. `None` reads from the start.
    pub async fn users_after(&self, after: Option<After>) -> Result<Vec<LegacyUser>> {
        let sql = format!(
            "SELECT id, email::text AS email, email_confirmed_at, created_at,
                    coalesce(updated_at, created_at) AS updated_at, deleted_at
               FROM {auth}.users
              WHERE ($1::timestamptz IS NULL
                     OR (coalesce(updated_at, created_at), id) > ($1, $2))
              ORDER BY coalesce(updated_at, created_at), id
              LIMIT $3",
            auth = self.auth
        );
        Ok(sqlx::query_as(&sql)
            .bind(after.map(|a| a.updated_at))
            .bind(after.map(|a| a.id).unwrap_or_default())
            .bind(BATCH)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn all_user_ids(&self) -> Result<Vec<Uuid>> {
        let sql = format!("SELECT id FROM {}.users", self.auth);
        Ok(sqlx::query_scalar(&sql).fetch_all(&self.pool).await?)
    }

    pub async fn profiles_after(&self, after: Option<After>) -> Result<Vec<LegacyProfile>> {
        let sql = format!(
            "SELECT id, full_name, phone, username, kyc_status, naira_balance,
                    is_blocked, blocked_reason, updated_at,
                    to_jsonb(p) - 'naira_balance' AS profile
               FROM {app}.profiles p
              WHERE ($1::timestamptz IS NULL OR (updated_at, id) > ($1, $2))
              ORDER BY updated_at, id
              LIMIT $3",
            app = self.app
        );
        Ok(sqlx::query_as(&sql)
            .bind(after.map(|a| a.updated_at))
            .bind(after.map(|a| a.id).unwrap_or_default())
            .bind(BATCH)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn transactions_after(&self, after: Option<After>) -> Result<Vec<LegacyTransaction>> {
        let sql = format!(
            "SELECT id, user_id, type, title, sub_title, status, amount, currency,
                    reference, created_at, coalesce(updated_at, created_at) AS updated_at,
                    to_jsonb(t) AS raw
               FROM {app}.transactions t
              WHERE ($1::timestamptz IS NULL
                     OR (coalesce(updated_at, created_at), id) > ($1, $2))
              ORDER BY coalesce(updated_at, created_at), id
              LIMIT $3",
            app = self.app
        );
        Ok(sqlx::query_as(&sql)
            .bind(after.map(|a| a.updated_at))
            .bind(after.map(|a| a.id).unwrap_or_default())
            .bind(BATCH)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn withdrawals_since(&self, since: DateTime<Utc>) -> Result<Vec<LegacyWithdrawal>> {
        let sql = format!(
            "SELECT id, user_id, status, created_at FROM {app}.withdrawals
              WHERE created_at >= $1 ORDER BY created_at",
            app = self.app
        );
        Ok(sqlx::query_as(&sql).bind(since).fetch_all(&self.pool).await?)
    }

    /// The live balance of one profile, or an error when there is not exactly
    /// one readable row. Never a silent zero.
    pub async fn balance_of(&self, legacy_user_id: Uuid) -> Result<Decimal> {
        let sql = format!("SELECT naira_balance FROM {}.profiles WHERE id = $1", self.app);
        let rows: Vec<Option<Decimal>> =
            sqlx::query_scalar(&sql).bind(legacy_user_id).fetch_all(&self.pool).await?;
        match rows.as_slice() {
            [balance] => Ok(balance.unwrap_or(Decimal::ZERO)),
            other => bail!("expected one profile for {legacy_user_id}, found {}", other.len()),
        }
    }

    /// Locks a profile for the move, in one Supabase transaction.
    ///
    /// The row lock is taken first, so every website write to this profile is
    /// either fully before the balance read here or waits behind the lock and
    /// then meets the guard trigger. The read time is `clock_timestamp()` after
    /// the lock, so anything the snapshot includes happened strictly before it:
    /// the late-credit rule (`updated_at > read_at`) can never count it twice.
    ///
    /// Safe to repeat: a profile already locked by us is read again, not
    /// re-locked, so a crash after this commits and before our side records it
    /// simply re-reads the same, still-guarded balance.
    pub async fn lock_profile(&self, legacy_user_id: Uuid) -> Result<LockOutcome> {
        let mut tx = self.pool.begin().await?;

        let sql = format!(
            "SELECT naira_balance, is_blocked, blocked_reason
               FROM {app}.profiles WHERE id = $1 FOR UPDATE",
            app = self.app
        );
        let rows: Vec<(Option<Decimal>, bool, Option<String>)> =
            sqlx::query_as(&sql).bind(legacy_user_id).fetch_all(&mut *tx).await?;
        let (balance, is_blocked, reason) = match rows.as_slice() {
            [row] => row.clone(),
            other => bail!(
                "expected one profile for {legacy_user_id}, found {} (missing, or hidden from naivolt_sync)",
                other.len()
            ),
        };
        let balance = balance.unwrap_or(Decimal::ZERO);
        if balance < Decimal::ZERO {
            bail!("profile {legacy_user_id} has a negative balance {balance}");
        }

        let already_ours = is_blocked && reason.as_deref() == Some(super::MOVED_REASON);
        if is_blocked && !already_ours {
            // Blocked by the old app's own staff. Moving the money would walk
            // round whatever they blocked it for.
            tx.rollback().await?;
            return Ok(LockOutcome::Deferred(format!(
                "blocked on the old app: {}",
                reason.unwrap_or_else(|| "no reason given".into())
            )));
        }

        if !already_ours {
            if let Some(why) = self.pending_blocker(&mut tx, legacy_user_id).await? {
                tx.rollback().await?;
                return Ok(LockOutcome::Deferred(why));
            }
            let sql = format!(
                "UPDATE {app}.profiles
                    SET is_blocked = true, blocked_reason = $2, blocked_at = now()
                  WHERE id = $1",
                app = self.app
            );
            sqlx::query(&sql)
                .bind(legacy_user_id)
                .bind(super::MOVED_REASON)
                .execute(&mut *tx)
                .await?;
        }

        // Read the clock last, after every lock this transaction takes.
        let read_at: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(LockOutcome::Locked { balance, read_at })
    }

    /// Why this user must wait, if anything is still in flight on the old side.
    async fn pending_blocker(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        legacy_user_id: Uuid,
    ) -> Result<Option<String>> {
        let sql = format!(
            "SELECT count(*) FROM {app}.withdrawals
              WHERE user_id = $1 AND status IN ('pending', 'processing')",
            app = self.app
        );
        let withdrawals: i64 = sqlx::query_scalar(&sql).bind(legacy_user_id).fetch_one(&mut **tx).await?;
        if withdrawals > 0 {
            return Ok(Some("a withdrawal on the old app is still being processed".into()));
        }
        let sql = format!(
            "SELECT count(*) FROM {app}.transactions
              WHERE user_id = $1 AND type = 'deposit' AND status = 'pending'
                AND created_at > now() - interval '24 hours'",
            app = self.app
        );
        let deposits: i64 = sqlx::query_scalar(&sql).bind(legacy_user_id).fetch_one(&mut **tx).await?;
        if deposits > 0 {
            return Ok(Some("a deposit on the old app started in the last 24 hours".into()));
        }
        Ok(None)
    }
}
