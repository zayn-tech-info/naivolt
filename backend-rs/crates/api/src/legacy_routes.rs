//! Admin view of the legacy migration (spec 0006, AC-9 and AC-10).
//!
//! Read routes need an admin; anything that changes state also needs that
//! admin's authenticator session. There is deliberately no route that unlocks a
//! Supabase profile or posts a migration journal by hand.

use crate::admin_routes::{authorise, require_operator};
use crate::error::{ApiError, ApiResult};
use crate::legacy::migrate::{self, Outcome};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/legacy/overview", get(overview))
        .route("/admin/legacy/users", get(list_users))
        .route("/admin/legacy/users/:legacy_user_id/retry", post(retry))
        .route("/admin/legacy/alerts", get(list_alerts))
        .route("/admin/legacy/alerts/:id/resolve", post(resolve_alert))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Overview {
    configured: bool,
    moves_enabled: bool,
    counts: Counts,
    snapshot_total: Decimal,
    credited_total: Decimal,
    open_alerts_info: i64,
    open_alerts_critical: i64,
    sync_lag_seconds: Option<i64>,
    last_full_reconcile_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct Counts {
    synced: i64,
    deferred: i64,
    locked: i64,
    migrated: i64,
}

async fn overview(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Overview>> {
    authorise(&state, &headers).await?;
    let row: (i64, i64, i64, i64, Decimal, Decimal, i64, i64, Option<i64>, Option<DateTime<Utc>>) =
        sqlx::query_as(
            "SELECT
               count(*) FILTER (WHERE state = 'synced'),
               count(*) FILTER (WHERE state = 'deferred'),
               count(*) FILTER (WHERE state = 'locked'),
               count(*) FILTER (WHERE state = 'migrated'),
               coalesce(sum(balance_snapshot) FILTER (WHERE state IN ('locked','migrated')), 0),
               coalesce(sum(credited_total), 0),
               (SELECT count(*) FROM legacy_alerts WHERE resolved_at IS NULL AND severity = 'info'),
               (SELECT count(*) FROM legacy_alerts WHERE resolved_at IS NULL AND severity = 'critical'),
               (SELECT extract(epoch FROM now() - min(last_run_at))::bigint FROM legacy_sync_cursor),
               (SELECT min(last_full_reconcile_at) FROM legacy_sync_cursor)
             FROM legacy_accounts",
        )
        .fetch_one(&state.db)
        .await?;
    Ok(Json(Overview {
        configured: state.legacy.is_some(),
        moves_enabled: state.legacy.as_ref().is_some_and(|l| l.enabled),
        counts: Counts { synced: row.0, deferred: row.1, locked: row.2, migrated: row.3 },
        snapshot_total: row.4,
        credited_total: row.5,
        open_alerts_info: row.6,
        open_alerts_critical: row.7,
        sync_lag_seconds: row.8,
        last_full_reconcile_at: row.9,
    }))
}

#[derive(Deserialize)]
struct UsersQuery {
    state: Option<String>,
    q: Option<String>,
    /// `updated_at` of the last row of the previous page.
    cursor: Option<DateTime<Utc>>,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct LegacyUserRow {
    legacy_user_id: Uuid,
    user_id: Uuid,
    email: String,
    full_name: Option<String>,
    state: String,
    balance_snapshot: Option<Decimal>,
    credited_total: Decimal,
    last_seen_balance: Option<Decimal>,
    defer_reason: Option<String>,
    locked_at: Option<DateTime<Utc>>,
    migrated_at: Option<DateTime<Utc>>,
    deleted_in_legacy: bool,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsersPage {
    items: Vec<LegacyUserRow>,
    next_cursor: Option<DateTime<Utc>>,
}

const PAGE: i64 = 50;

async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<UsersQuery>,
) -> ApiResult<Json<UsersPage>> {
    authorise(&state, &headers).await?;
    if let Some(s) = query.state.as_deref() {
        if !matches!(s, "synced" | "deferred" | "locked" | "migrated") {
            return Err(ApiError::BadRequest("unknown state".into()));
        }
    }
    let items: Vec<LegacyUserRow> = sqlx::query_as(
        "SELECT legacy_user_id, user_id, email, full_name, state::text AS state, balance_snapshot,
                credited_total, last_seen_balance, defer_reason, locked_at, migrated_at,
                deleted_in_legacy, updated_at
           FROM legacy_accounts
          WHERE ($1::text IS NULL OR state::text = $1)
            AND ($2::text IS NULL OR email ILIKE '%' || $2 || '%' OR full_name ILIKE '%' || $2 || '%')
            AND ($3::timestamptz IS NULL OR updated_at < $3)
          ORDER BY updated_at DESC
          LIMIT $4",
    )
    .bind(&query.state)
    .bind(query.q.as_deref().map(str::trim).filter(|q| !q.is_empty()))
    .bind(query.cursor)
    .bind(PAGE)
    .fetch_all(&state.db)
    .await?;
    let next_cursor = (items.len() as i64 == PAGE).then(|| items.last().map(|r| r.updated_at)).flatten();
    Ok(Json(UsersPage { items, next_cursor }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RetryResult {
    state: &'static str,
}

async fn retry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(legacy_user_id): Path<Uuid>,
) -> ApiResult<Json<RetryResult>> {
    require_operator(&state, &headers).await?;
    let legacy = state.legacy.clone().ok_or(ApiError::NotFound)?;
    if !legacy.enabled {
        return Err(ApiError::Conflict("Moves are switched off.".into()));
    }
    let row: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT user_id, state::text,
                state = 'locked' AND locked_at > now() - interval '10 minutes'
           FROM legacy_accounts WHERE legacy_user_id = $1",
    )
    .bind(legacy_user_id)
    .fetch_optional(&state.db)
    .await?;
    let (user_id, current, recently_locked) = row.ok_or(ApiError::NotFound)?;
    if current == "migrated" {
        return Err(ApiError::Conflict("This user has already moved.".into()));
    }
    if recently_locked {
        return Err(ApiError::Conflict("This move started under 10 minutes ago; it may still finish on its own.".into()));
    }
    let outcome = migrate::migrate(&state, &legacy, user_id)
        .await
        .map_err(ApiError::Internal)?;
    Ok(Json(RetryResult {
        state: match outcome {
            Outcome::Migrated => "migrated",
            Outcome::Deferred => "deferred",
            Outcome::Pending | Outcome::NotApplicable => "pending",
        },
    }))
}

#[derive(Deserialize)]
struct AlertsQuery {
    open: Option<bool>,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct AlertRow {
    id: Uuid,
    severity: String,
    kind: String,
    legacy_user_id: Option<Uuid>,
    detail: Value,
    created_at: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
    resolved_by: Option<String>,
}

async fn list_alerts(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AlertsQuery>,
) -> ApiResult<Json<Vec<AlertRow>>> {
    authorise(&state, &headers).await?;
    let rows: Vec<AlertRow> = sqlx::query_as(
        "SELECT id, severity, kind, legacy_user_id, detail, created_at, resolved_at, resolved_by
           FROM legacy_alerts
          WHERE NOT $1 OR resolved_at IS NULL
          ORDER BY created_at DESC
          LIMIT 200",
    )
    .bind(query.open.unwrap_or(true))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

async fn resolve_alert(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<AlertRow>> {
    require_operator(&state, &headers).await?;
    let email = authorise(&state, &headers).await?;
    let row: Option<AlertRow> = sqlx::query_as(
        "UPDATE legacy_alerts SET resolved_at = now(), resolved_by = $2
          WHERE id = $1 AND resolved_at IS NULL
          RETURNING id, severity, kind, legacy_user_id, detail, created_at, resolved_at, resolved_by",
    )
    .bind(id)
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;
    row.map(Json).ok_or(ApiError::NotFound)
}
