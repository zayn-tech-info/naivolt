//! The move: lock the balance in Supabase, then credit it here, exactly once.
//!
//! Two of our transactions bracket one Supabase transaction:
//!
//! 1. our row lock → Supabase lock (commits) → our state `locked` + snapshot
//! 2. our row lock → opening journal → state `migrated`
//!
//! A crash after Supabase commits but before (1) records it leaves our state
//! `synced`; the next attempt re-reads the already locked, guard-protected
//! balance. A crash between (1) and (2) leaves `locked`, which the sweep
//! finishes. The journal's idempotency key makes a replay of (2) a no-op.

use super::source::LockOutcome;
use super::Legacy;
use crate::payout_routes::{lock_user_ngn_account, platform_account};
use crate::state::AppState;
use anyhow::{anyhow, bail, Result};
use naivolt_core::asset::Asset;
use naivolt_ledger::account::AccountKind;
use naivolt_ledger::journal::{JournalBuilder, JournalKind};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Not a legacy user, or moves are switched off.
    NotApplicable,
    Migrated,
    Deferred,
    /// Started but not finished; the sweep completes it.
    Pending,
}

impl Outcome {
    /// The `migration` field of the sign-in response.
    pub fn as_response(self) -> Option<&'static str> {
        match self {
            Outcome::NotApplicable => None,
            Outcome::Migrated => Some("migrated"),
            Outcome::Deferred => Some("deferred"),
            Outcome::Pending => Some("pending"),
        }
    }
}

/// Called after sign-in. Never fails the sign-in: any error or a slow Supabase
/// becomes `Pending`, and the sweep finishes the job.
pub async fn on_sign_in(state: &AppState, user_id: Uuid) -> Outcome {
    let Some(legacy) = state.legacy.as_deref() else { return Outcome::NotApplicable };
    if !legacy.enabled {
        return Outcome::NotApplicable;
    }
    match tokio::time::timeout(legacy.timings.sign_in_budget, migrate(state, legacy, user_id)).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(err)) => {
            tracing::warn!(%user_id, error = ?err, "legacy move did not finish at sign-in; the sweep will");
            Outcome::Pending
        }
        Err(_) => {
            tracing::warn!(%user_id, "legacy move timed out at sign-in; the sweep will finish it");
            Outcome::Pending
        }
    }
}

#[derive(sqlx::FromRow)]
struct AccountRow {
    legacy_user_id: Uuid,
    state: String,
}

/// Moves one user, or finishes a move in progress. Safe to call any number of
/// times, concurrently.
pub async fn migrate(state: &AppState, legacy: &Legacy, user_id: Uuid) -> Result<Outcome> {
    if let Some(only) = &legacy.only_emails {
        let email: Option<String> = sqlx::query_scalar("SELECT email FROM legacy_accounts WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
        if !email.is_some_and(|e| only.contains(&e)) {
            return Ok(Outcome::NotApplicable);
        }
    }
    let mut tx = state.db.begin().await?;
    let row: Option<AccountRow> = sqlx::query_as(
        "SELECT legacy_user_id, state::text AS state FROM legacy_accounts
          WHERE user_id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else { return Ok(Outcome::NotApplicable) };

    match row.state.as_str() {
        "migrated" => return Ok(Outcome::Migrated),
        "locked" => {}
        "synced" | "deferred" => {
            // Holding our row lock across this call serialises concurrent
            // sign-ins for one user; Supabase statement and lock timeouts
            // bound how long that can last.
            match legacy.source.lock_profile(row.legacy_user_id).await? {
                LockOutcome::Deferred(reason) => {
                    sqlx::query(
                        "UPDATE legacy_accounts
                            SET state = 'deferred', defer_reason = $2, updated_at = now()
                          WHERE legacy_user_id = $1",
                    )
                    .bind(row.legacy_user_id)
                    .bind(&reason)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    tracing::info!(%user_id, %reason, "legacy move deferred");
                    return Ok(Outcome::Deferred);
                }
                LockOutcome::Locked { balance, read_at } => {
                    sqlx::query(
                        "UPDATE legacy_accounts
                            SET state = 'locked', balance_snapshot = $2, last_seen_balance = $2,
                                locked_at = $3, defer_reason = NULL, updated_at = now()
                          WHERE legacy_user_id = $1",
                    )
                    .bind(row.legacy_user_id)
                    .bind(balance)
                    .bind(read_at)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    tx = state.db.begin().await?;
                }
            }
        }
        other => bail!("unknown legacy state {other}"),
    }

    credit_opening(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(Outcome::Migrated)
}

/// Posts the opening balance of a `locked` account and marks it migrated.
async fn credit_opening(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<()> {
    let (legacy_user_id, state, snapshot): (Uuid, String, Option<Decimal>) = sqlx::query_as(
        "SELECT legacy_user_id, state::text, balance_snapshot FROM legacy_accounts
          WHERE user_id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?;
    if state == "migrated" {
        return Ok(());
    }
    if state != "locked" {
        bail!("cannot credit a legacy account in state {state}");
    }
    let snapshot = snapshot.ok_or_else(|| anyhow!("locked account {legacy_user_id} has no snapshot"))?;

    let journal_id = if snapshot > Decimal::ZERO {
        Some(post_credit(tx, user_id, &format!("legacy-open:{legacy_user_id}"), snapshot).await?)
    } else {
        None
    };

    sqlx::query(
        "UPDATE legacy_accounts
            SET state = 'migrated', credited_total = credited_total + $2,
                opening_journal_id = $3, migrated_at = now(), updated_at = now()
          WHERE legacy_user_id = $1",
    )
    .bind(legacy_user_id)
    .bind(snapshot)
    .bind(journal_id)
    .execute(&mut **tx)
    .await?;
    tracing::info!(%user_id, %legacy_user_id, %snapshot, "legacy balance moved");
    Ok(())
}

/// Credits naira that landed in Supabase after the move, keyed by the legacy
/// transaction that caused it. Returns false when it was already credited.
pub async fn credit_late(
    state: &AppState,
    legacy_transaction_id: Uuid,
) -> Result<bool> {
    let mut tx = state.db.begin().await?;
    let row: Option<(Uuid, Uuid, Decimal, Option<Uuid>)> = sqlx::query_as(
        "SELECT t.legacy_user_id, t.user_id, t.amount, t.late_journal_id
           FROM legacy_transactions t
          WHERE t.legacy_id = $1 FOR UPDATE",
    )
    .bind(legacy_transaction_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((legacy_user_id, user_id, amount, late_journal_id)) = row else {
        bail!("legacy transaction {legacy_transaction_id} is not synced");
    };
    if late_journal_id.is_some() {
        return Ok(false);
    }
    // Lock the account row too, so a late credit and the opening credit of the
    // same user serialise.
    sqlx::query("SELECT 1 FROM legacy_accounts WHERE legacy_user_id = $1 FOR UPDATE")
        .bind(legacy_user_id)
        .execute(&mut *tx)
        .await?;

    let amount = amount.round_dp(2);
    if amount <= Decimal::ZERO {
        bail!("late credit {legacy_transaction_id} has a non-positive amount {amount}");
    }
    let journal_id =
        post_credit(&mut tx, user_id, &format!("legacy-late:{legacy_transaction_id}"), amount).await?;
    sqlx::query("UPDATE legacy_transactions SET late_journal_id = $2 WHERE legacy_id = $1")
        .bind(legacy_transaction_id)
        .bind(journal_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE legacy_accounts SET credited_total = credited_total + $2, updated_at = now()
          WHERE legacy_user_id = $1",
    )
    .bind(legacy_user_id)
    .bind(amount)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(%user_id, %legacy_transaction_id, %amount, "legacy late credit posted");
    Ok(true)
}

/// One `legacy_migration` journal: debit the Paystack float (where the legacy
/// naira physically is), credit the user's naira liability.
async fn post_credit(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    key: &str,
    amount: Decimal,
) -> Result<Uuid> {
    let user_account = lock_user_ngn_account(tx, user_id)
        .await
        .map_err(|e| anyhow!("locking user naira account: {e:?}"))?;
    let float_account = platform_account(tx, AccountKind::NgnFloat)
        .await
        .map_err(|e| anyhow!("finding the naira float account: {e:?}"))?;
    let journal = JournalBuilder::new(JournalKind::LegacyMigration, key.to_owned(), key.to_owned())
        .entry(float_account, AccountKind::NgnFloat, Asset::Ngn, amount)
        .entry(user_account, AccountKind::UserNgn, Asset::Ngn, -amount)
        .build()
        .map_err(|e| anyhow!(e))?;
    let outcome = journal.post(tx).await.map_err(|e| anyhow!(e))?;
    Ok(outcome.journal_id())
}

/// Freezes a user's naira (see migration 0028's trigger) after a balance fell
/// on a moved Supabase account, until an operator has looked.
pub async fn freeze(state: &AppState, user_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE users SET status = 'frozen' WHERE id = $1 AND status = 'active'")
        .bind(user_id)
        .execute(&state.db)
        .await?;
    Ok(())
}
