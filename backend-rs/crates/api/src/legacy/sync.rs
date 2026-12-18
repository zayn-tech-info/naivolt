//! Mirrors legacy users, profiles and transactions into our database.
//!
//! Every write is an upsert keyed on the Supabase id, so reading a row twice is
//! harmless. That is what lets the poll re-read a few seconds of overlap, and
//! the hourly full pass re-read everything, without bookkeeping.

use super::alerts::{raise, Severity};
use super::source::{After, LegacyProfile, LegacySource, LegacyTransaction, LegacyUser, BATCH};
use super::{direction_of, migrate, normalise_email};
use crate::auth_routes::{create_account, NewIdentity};
use crate::state::AppState;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use serde_json::json;
use uuid::Uuid;

/// Re-read this much before the stored watermark, so a row committed late with
/// an earlier `updated_at` (clock skew, a long transaction) is not skipped.
const OVERLAP_SECONDS: i64 = 5;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PassStats {
    pub users: usize,
    pub profiles: usize,
    pub transactions: usize,
}

/// One incremental pass: everything changed since each source's watermark.
pub async fn poll(state: &AppState, source: &LegacySource) -> Result<PassStats> {
    pass(state, source, false).await
}

/// Everything, from the start. Also marks accounts whose Supabase user is gone.
pub async fn full_pass(state: &AppState, source: &LegacySource) -> Result<PassStats> {
    let stats = pass(state, source, true).await?;

    let live: Vec<Uuid> = source.all_user_ids().await?;
    let gone: Vec<(Uuid, String, Option<Decimal>)> = sqlx::query_as(
        "UPDATE legacy_accounts SET deleted_in_legacy = true, updated_at = now()
          WHERE NOT deleted_in_legacy AND NOT (legacy_user_id = ANY($1))
          RETURNING legacy_user_id, state::text, last_seen_balance",
    )
    .bind(&live)
    .fetch_all(&state.db)
    .await?;
    for (id, account_state, balance) in gone {
        if account_state != "migrated" && balance.unwrap_or_default() > Decimal::ZERO {
            raise(state, &format!("deleted-with-balance:{id}"), Severity::Critical, "deleted_with_balance",
                Some(id), json!({ "state": account_state, "balance": balance })).await?;
        }
    }

    sqlx::query("UPDATE legacy_sync_cursor SET last_full_reconcile_at = now()")
        .execute(&state.db)
        .await?;
    Ok(stats)
}

async fn pass(state: &AppState, source: &LegacySource, full: bool) -> Result<PassStats> {
    let mut stats = PassStats::default();
    // Users first: profiles and transactions attach to the accounts they create.
    stats.users = drain(
        state,
        "auth_users",
        full,
        |after| source.users_after(after),
        |row: &LegacyUser| (row.updated_at.or(row.created_at).unwrap_or_else(Utc::now), row.id),
        |row| async move { apply_user(state, &row).await },
    )
    .await?;
    stats.profiles = drain(
        state,
        "profiles",
        full,
        |after| source.profiles_after(after),
        |row: &LegacyProfile| (row.updated_at, row.id),
        |row| async move { apply_profile(state, &row).await },
    )
    .await?;
    stats.transactions = drain(
        state,
        "transactions",
        full,
        |after| source.transactions_after(after),
        |row: &LegacyTransaction| (row.updated_at.unwrap_or(row.created_at), row.id),
        |row| async move { apply_transaction(state, &row).await },
    )
    .await?;
    Ok(stats)
}

/// Reads one source in keyset batches from its watermark, applies every row,
/// and stores the new watermark.
async fn drain<R, Fetch, FetchFut, Key, Apply, ApplyFut>(
    state: &AppState,
    cursor: &str,
    full: bool,
    fetch: Fetch,
    key: Key,
    apply: Apply,
) -> Result<usize>
where
    Fetch: Fn(Option<After>) -> FetchFut,
    FetchFut: std::future::Future<Output = Result<Vec<R>>>,
    Key: Fn(&R) -> (DateTime<Utc>, Uuid),
    Apply: Fn(R) -> ApplyFut,
    ApplyFut: std::future::Future<Output = Result<()>>,
{
    let watermark: Option<DateTime<Utc>> = if full {
        None
    } else {
        sqlx::query_scalar("SELECT watermark FROM legacy_sync_cursor WHERE source = $1")
            .bind(cursor)
            .fetch_one(&state.db)
            .await?
    };
    let mut after = watermark.map(|w| After {
        updated_at: w - Duration::seconds(OVERLAP_SECONDS),
        id: Uuid::nil(),
    });
    let mut newest = watermark;
    let mut applied = 0;

    loop {
        let rows = fetch(after).await?;
        let count = rows.len();
        for row in rows {
            let (ts, id) = key(&row);
            if let Err(err) = apply(row).await {
                // One bad row must not stall every row behind it. It is retried
                // on the next full pass and logged loudly until then.
                tracing::error!(%cursor, %id, error = ?err, "legacy row failed to apply");
            }
            after = Some(After { updated_at: ts, id });
            newest = Some(newest.map_or(ts, |n| n.max(ts)));
            applied += 1;
        }
        if (count as i64) < BATCH {
            break;
        }
    }

    sqlx::query(
        "UPDATE legacy_sync_cursor SET watermark = coalesce($2, watermark), last_run_at = now()
          WHERE source = $1",
    )
    .bind(cursor)
    .bind(newest)
    .execute(&state.db)
    .await?;
    Ok(applied)
}

pub async fn apply_user(state: &AppState, row: &LegacyUser) -> Result<()> {
    let existing: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT user_id, email, state::text FROM legacy_accounts WHERE legacy_user_id = $1",
    )
    .bind(row.id)
    .fetch_optional(&state.db)
    .await?;

    let email = row.email.as_deref().and_then(normalise_email);
    let Some(email) = email else {
        raise(state, &format!("no-email:{}", row.id), Severity::Info, "no_email", Some(row.id), json!({})).await?;
        return Ok(());
    };

    if let Some((user_id, known_email, account_state)) = existing {
        sqlx::query(
            "UPDATE legacy_accounts
                SET email_confirmed = $2, legacy_updated_at = $3,
                    deleted_in_legacy = $4, synced_at = now(), updated_at = now()
              WHERE legacy_user_id = $1",
        )
        .bind(row.id)
        .bind(row.email_confirmed_at.is_some())
        .bind(row.updated_at)
        .bind(row.deleted_at.is_some())
        .execute(&state.db)
        .await?;

        if row.deleted_at.is_some() && account_state != "migrated" {
            raise(state, &format!("deleted:{}", row.id), Severity::Info, "deleted_in_legacy", Some(row.id),
                json!({ "state": account_state })).await?;
        }

        if email != known_email {
            if account_state == "synced" {
                change_email(state, row.id, user_id, &known_email, &email).await?;
            } else {
                raise(state, &format!("email-changed:{}:{email}", row.id), Severity::Info, "email_changed_after_move",
                    Some(row.id), json!({ "from": known_email, "to": email, "state": account_state })).await?;
            }
        }
        return Ok(());
    }

    // New to us. Two guards before creating anything.
    let taken_by_legacy: Option<Uuid> =
        sqlx::query_scalar("SELECT legacy_user_id FROM legacy_accounts WHERE email = $1")
            .bind(&email)
            .fetch_optional(&state.db)
            .await?;
    if let Some(other) = taken_by_legacy {
        raise(state, &format!("duplicate-email:{}", row.id), Severity::Info, "duplicate_email", Some(row.id),
            json!({ "email": email, "other_legacy_user": other })).await?;
        return Ok(());
    }
    let taken_by_native: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users WHERE lower(email) = $1
         UNION SELECT user_id FROM identities WHERE lower(email) = $1 OR (provider = 'email' AND subject = $1)
         LIMIT 1",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;
    if let Some(native) = taken_by_native {
        // Merging a custodial account automatically could hand one person's
        // funds to another; a human decides (runbook in LEGACY.md).
        raise(state, &format!("native-collision:{}", row.id), Severity::Critical, "email_belongs_to_native_user",
            Some(row.id), json!({ "email": email, "user_id": native })).await?;
        return Ok(());
    }

    let mut tx = state.db.begin().await?;
    let label = format!("legacy:{}", row.id);
    let user_id = create_account(
        &mut tx,
        &state.addresses,
        None,
        Some(&email),
        NewIdentity {
            provider: "email",
            subject: &email,
            email: Some(&email),
            phone: None,
            verified_at: row.email_confirmed_at,
        },
        &label,
    )
    .await
    .map_err(|e| anyhow::anyhow!("creating account for legacy user {}: {e:?}", row.id))?;

    sqlx::query(
        "INSERT INTO legacy_accounts
            (legacy_user_id, user_id, email, email_confirmed, legacy_created_at,
             legacy_updated_at, deleted_in_legacy)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(row.id)
    .bind(user_id)
    .bind(&email)
    .bind(row.email_confirmed_at.is_some())
    .bind(row.created_at)
    .bind(row.updated_at)
    .bind(row.deleted_at.is_some())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn change_email(state: &AppState, legacy_user_id: Uuid, user_id: Uuid, from: &str, to: &str) -> Result<()> {
    let mut tx = state.db.begin().await?;
    let clash: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM identities WHERE provider = 'email' AND subject = $1 AND user_id <> $2",
    )
    .bind(to)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;
    if clash.is_some() {
        raise(state, &format!("email-change-clash:{legacy_user_id}:{to}"), Severity::Critical, "email_change_clash",
            Some(legacy_user_id), json!({ "from": from, "to": to })).await?;
        return Ok(());
    }
    // The new address is unproven until the person signs in with it.
    sqlx::query(
        "UPDATE identities SET subject = $3, email = $3, verified_at = NULL
          WHERE user_id = $1 AND provider = 'email' AND subject = $2",
    )
    .bind(user_id)
    .bind(from)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE users SET email = $2 WHERE id = $1")
        .bind(user_id)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE legacy_accounts SET email = $2, updated_at = now() WHERE legacy_user_id = $1")
        .bind(legacy_user_id)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn apply_profile(state: &AppState, row: &LegacyProfile) -> Result<()> {
    let account: Option<(Uuid, String, Option<Decimal>, Option<Decimal>, Decimal)> = sqlx::query_as(
        "SELECT user_id, state::text, last_seen_balance, balance_snapshot, credited_total
           FROM legacy_accounts WHERE legacy_user_id = $1",
    )
    .bind(row.id)
    .fetch_optional(&state.db)
    .await?;
    let Some((user_id, account_state, last_seen, snapshot, credited)) = account else {
        // Its user has no email, or has not been synced yet; the next pass
        // picks the profile up once the account exists.
        return Ok(());
    };
    let balance = row.naira_balance.unwrap_or(Decimal::ZERO).round_dp(2);

    sqlx::query(
        "UPDATE legacy_accounts
            SET full_name = $2, phone = $3, username = $4, kyc_status = $5, profile = $6,
                last_seen_balance = $7, synced_at = now(), updated_at = now()
          WHERE legacy_user_id = $1",
    )
    .bind(row.id)
    .bind(&row.full_name)
    .bind(&row.phone)
    .bind(&row.username)
    .bind(&row.kyc_status)
    .bind(&row.profile)
    .bind(balance)
    .execute(&state.db)
    .await?;

    if let Some(name) = row.full_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        sqlx::query("UPDATE users SET display_name = $2 WHERE id = $1 AND display_name IS NULL")
            .bind(user_id)
            .bind(name)
            .execute(&state.db)
            .await?;
    }

    if matches!(account_state.as_str(), "locked" | "migrated") {
        let still_locked = row.is_blocked && row.blocked_reason.as_deref() == Some(super::MOVED_REASON);
        if !still_locked {
            raise(state, &format!("unlocked:{}:{}", row.id, row.updated_at.timestamp()), Severity::Critical,
                "moved_account_unlocked", Some(row.id),
                json!({ "is_blocked": row.is_blocked, "blocked_reason": row.blocked_reason })).await?;
        }
        check_moved_balance(state, row.id, user_id, balance, last_seen, snapshot, credited).await?;
    }
    Ok(())
}

/// A moved profile's Supabase balance may only ever rise (a late credit). A
/// fall means money left an account we have already credited: freeze, alert.
async fn check_moved_balance(
    state: &AppState,
    legacy_user_id: Uuid,
    user_id: Uuid,
    balance: Decimal,
    last_seen: Option<Decimal>,
    snapshot: Option<Decimal>,
    credited: Decimal,
) -> Result<()> {
    let floor = last_seen.or(snapshot).unwrap_or_default();
    if balance < floor {
        migrate::freeze(state, user_id).await?;
        raise(state, &format!("balance-fell:{legacy_user_id}:{balance}"), Severity::Critical,
            "moved_balance_fell", Some(legacy_user_id),
            json!({ "was": floor, "now": balance, "credited_total": credited, "user_frozen": true })).await?;
    }
    Ok(())
}

pub async fn apply_transaction(state: &AppState, row: &LegacyTransaction) -> Result<()> {
    let account: Option<(Uuid, String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT user_id, state::text, locked_at FROM legacy_accounts WHERE legacy_user_id = $1",
    )
    .bind(row.user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((user_id, account_state, locked_at)) = account else { return Ok(()) };

    let direction = match direction_of(&row.kind) {
        Some(d) => d,
        None => {
            raise(state, &format!("unknown-type:{}", row.kind), Severity::Info, "unknown_transaction_type",
                None, json!({ "type": row.kind, "example": row.id })).await?;
            "out"
        }
    };

    let previous_status: Option<String> =
        sqlx::query_scalar("SELECT status FROM legacy_transactions WHERE legacy_id = $1")
            .bind(row.id)
            .fetch_optional(&state.db)
            .await?;

    sqlx::query(
        "INSERT INTO legacy_transactions
            (legacy_id, legacy_user_id, user_id, type, title, sub_title, status, amount,
             currency, direction, reference, created_at, updated_at, raw)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
         ON CONFLICT (legacy_id) DO UPDATE SET
             type = EXCLUDED.type, title = EXCLUDED.title, sub_title = EXCLUDED.sub_title,
             status = EXCLUDED.status, amount = EXCLUDED.amount, currency = EXCLUDED.currency,
             direction = EXCLUDED.direction, reference = EXCLUDED.reference,
             updated_at = EXCLUDED.updated_at, raw = EXCLUDED.raw",
    )
    .bind(row.id)
    .bind(row.user_id)
    .bind(user_id)
    .bind(&row.kind)
    .bind(&row.title)
    .bind(&row.sub_title)
    .bind(&row.status)
    .bind(row.amount)
    .bind(&row.currency)
    .bind(direction)
    .bind(&row.reference)
    .bind(row.created_at)
    .bind(row.updated_at)
    .bind(&row.raw)
    .execute(&state.db)
    .await?;

    // A late credit: naira that reached the Supabase balance after the lock read
    // it. `updated_at > locked_at` is exact because locked_at is the database
    // clock *after* the row lock (see LegacySource::lock_profile).
    let changed_at = row.updated_at.unwrap_or(row.created_at);
    let qualifies = matches!(account_state.as_str(), "locked" | "migrated")
        && matches!(row.kind.as_str(), "deposit" | "refund")
        && row.status == "completed"
        && row.currency.eq_ignore_ascii_case("NGN")
        && previous_status.as_deref() != Some("completed")
        && locked_at.is_some_and(|locked| changed_at > locked);
    if qualifies && migrate::credit_late(state, row.id).await? {
        raise(state, &format!("late-credit:{}", row.id), Severity::Info, "late_credit", Some(row.user_id),
            json!({ "transaction": row.id, "amount": row.amount, "type": row.kind })).await?;
    }
    Ok(())
}
