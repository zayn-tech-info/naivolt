//! The background loop: poll, full pass, sweep and daily reconcile.
//!
//! Runs inside the API process (like the funding reconciler), behind a Postgres
//! advisory lock, so two API processes never run two loops.

use super::alerts::{raise, Severity};
use super::migrate::{self, Outcome};
use super::{sync, Legacy};
use crate::state::AppState;
use anyhow::Result;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;

const WORKER_LOCK: i64 = 0x4c45_4741_4359; // "LEGACY"
const RECONCILE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// A `locked` account younger than this may still be finishing at sign-in.
const LOCKED_GRACE_MINUTES: i64 = 10;

pub fn spawn(state: AppState) {
    let Some(legacy) = state.legacy.clone() else { return };
    tracing::info!(enabled = legacy.enabled, "legacy sync started");
    tokio::spawn(async move {
        // Never run two loops: the second API process just idles.
        let mut lock_conn = loop {
            match try_lock(&state).await {
                Ok(Some(conn)) => break conn,
                Ok(None) => tokio::time::sleep(Duration::from_secs(60)).await,
                Err(err) => {
                    tracing::warn!(error = ?err, "legacy worker lock failed; retrying");
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
        };

        let mut last_full: Option<Instant> = None;
        let mut last_sweep: Option<Instant> = None;
        let mut last_reconcile: Option<Instant> = None;
        loop {
            let due = |last: Option<Instant>, every: Duration| last.map_or(true, |t| t.elapsed() >= every);

            if due(last_full, legacy.timings.full_pass) {
                match sync::full_pass(&state, &legacy.source).await {
                    Ok(stats) => tracing::info!(?stats, "legacy full pass done"),
                    Err(err) => tracing::warn!(error = ?err, "legacy full pass failed"),
                }
                last_full = Some(Instant::now());
            } else if let Err(err) = sync::poll(&state, &legacy.source).await {
                tracing::warn!(error = ?err, "legacy poll failed");
            }

            if due(last_sweep, legacy.timings.sweep) {
                if let Err(err) = sweep(&state, &legacy).await {
                    tracing::warn!(error = ?err, "legacy sweep failed");
                }
                last_sweep = Some(Instant::now());
            }

            if due(last_reconcile, RECONCILE_EVERY) {
                if let Err(err) = reconcile(&state, &legacy).await {
                    tracing::warn!(error = ?err, "legacy reconcile failed");
                }
                last_reconcile = Some(Instant::now());
            }

            // Keep the session holding the advisory lock alive.
            if sqlx::query("SELECT 1").execute(&mut *lock_conn).await.is_err() {
                tracing::error!("legacy worker lost its lock connection; stopping this loop");
                return;
            }
            tokio::time::sleep(legacy.timings.poll).await;
        }
    });
}

async fn try_lock(state: &AppState) -> Result<Option<sqlx::pool::PoolConnection<sqlx::Postgres>>> {
    let mut conn = state.db.acquire().await?;
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(WORKER_LOCK)
        .fetch_one(&mut *conn)
        .await?;
    Ok(got.then_some(conn))
}

/// Finishes `locked` moves and retries `deferred` ones. Only runs moves when
/// they are switched on.
pub async fn sweep(state: &AppState, legacy: &Legacy) -> Result<usize> {
    if !legacy.enabled {
        return Ok(0);
    }
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM legacy_accounts
          WHERE state = 'deferred'
             OR (state = 'locked' AND locked_at < now() - make_interval(mins => $1))
          ORDER BY updated_at
          LIMIT 100",
    )
    .bind(LOCKED_GRACE_MINUTES as i32)
    .fetch_all(&state.db)
    .await?;
    let mut finished = 0;
    for user_id in due {
        match migrate::migrate(state, legacy, user_id).await {
            Ok(Outcome::Migrated) => finished += 1,
            Ok(_) => {}
            Err(err) => tracing::warn!(%user_id, error = ?err, "legacy sweep could not move user"),
        }
    }
    Ok(finished)
}

/// The daily books check (AC-9):
/// - our journals for each moved user add up to what we say we credited;
/// - each moved user's live Supabase balance equals snapshot plus late credits
///   (lower is the signature of a double spend, higher an unexplained credit);
/// - no withdrawal was created on the old side after a user's lock.
pub async fn reconcile(state: &AppState, legacy: &Legacy) -> Result<()> {
    let mismatched: Vec<(Uuid, Decimal, Decimal)> = sqlx::query_as(
        "SELECT a.legacy_user_id, a.credited_total,
                coalesce((SELECT sum(-e.amount)
                            FROM ledger_journals j
                            JOIN ledger_entries e ON e.journal_id = j.id
                            JOIN ledger_accounts la ON la.id = e.account_id
                           WHERE j.kind = 'legacy_migration'
                             AND la.kind = 'user_ngn' AND la.user_id = a.user_id), 0)::numeric(18,2)
           FROM legacy_accounts a
          WHERE a.state IN ('locked', 'migrated')",
    )
    .fetch_all(&state.db)
    .await?;
    for (id, credited, journals) in mismatched.into_iter().filter(|(_, c, j)| c != j) {
        raise(state, &format!("journal-mismatch:{id}:{credited}:{journals}"), Severity::Critical,
            "journals_do_not_match_credited", Some(id), json!({ "credited_total": credited, "journals": journals })).await?;
    }

    let moved: Vec<(Uuid, Uuid, Decimal, Decimal, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT legacy_user_id, user_id, coalesce(balance_snapshot, 0), credited_total, locked_at
           FROM legacy_accounts WHERE state = 'migrated'",
    )
    .fetch_all(&state.db)
    .await?;
    for (legacy_user_id, user_id, snapshot, credited, _) in &moved {
        let live = match legacy.source.balance_of(*legacy_user_id).await {
            Ok(b) => b.round_dp(2),
            Err(err) => {
                raise(state, &format!("unreadable:{legacy_user_id}"), Severity::Critical, "moved_profile_unreadable",
                    Some(*legacy_user_id), json!({ "error": err.to_string() })).await?;
                continue;
            }
        };
        // credited_total = snapshot + late credits, and the live balance should
        // have risen by exactly the late credits.
        let expected = *credited;
        if live < expected {
            migrate::freeze(state, *user_id).await?;
            raise(state, &format!("reconcile-low:{legacy_user_id}:{live}"), Severity::Critical, "moved_balance_below_credited",
                Some(*legacy_user_id), json!({ "live": live, "expected": expected, "snapshot": snapshot, "user_frozen": true })).await?;
        } else if live > expected {
            raise(state, &format!("reconcile-high:{legacy_user_id}:{live}"), Severity::Info, "moved_balance_above_credited",
                Some(*legacy_user_id), json!({ "live": live, "expected": expected, "snapshot": snapshot })).await?;
        }
    }

    let earliest = moved.iter().filter_map(|m| m.4).min();
    if let Some(since) = earliest {
        let locks: std::collections::HashMap<Uuid, DateTime<Utc>> =
            moved.iter().filter_map(|m| m.4.map(|l| (m.0, l))).collect();
        for w in legacy.source.withdrawals_since(since).await? {
            if locks.get(&w.user_id).is_some_and(|locked| w.created_at >= *locked) {
                raise(state, &format!("withdrawal-after-move:{}", w.id), Severity::Critical, "withdrawal_after_move",
                    Some(w.user_id), json!({ "withdrawal": w.id, "status": w.status, "created_at": w.created_at })).await?;
            }
        }
    }
    tracing::info!(moved = moved.len(), "legacy reconcile done");
    Ok(())
}
