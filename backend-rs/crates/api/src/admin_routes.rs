//! Operator overview, search, TOTP sessions, supplier recheck, and held refunds.
//!
//! Every route needs a signed-in user whose *verified* email is on
//! `ADMIN_EMAILS` (the bootstrap owner) or on `admin_members` (people an
//! operator invited from the dashboard). Recheck, refund, selling switches,
//! and invites also need that same person's authenticator session. Money still
//! goes through the existing order transition. This is not the four role panel
//! in ARCHITECTURE.md §10.4 (no IP allowlist, no extra roles). Anyone else
//! gets a 404, so the routes do not advertise themselves.

use crate::error::{ApiError, ApiResult};
use crate::number_order_transitions::{self, OrderTransition, RefundStatus};
use crate::number_reconciler;
use crate::operator;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/overview", get(overview))
        .route("/admin/sell-settings", get(get_sell_settings).put(put_sell_settings))
        .route("/admin/activity", get(activity))
        .route("/admin/orders", get(list_orders))
        .route("/admin/orders/:id", get(order_detail))
        .route("/admin/orders/:id/recheck", post(recheck_order))
        .route("/admin/orders/:id/refund", post(refund_order))
        .route("/admin/me", get(admin_me))
        .route("/admin/operators", post(enroll_operator))
        .route("/admin/operator/session", post(create_session).delete(delete_session))
        .route("/admin/members", get(list_members).post(invite_member))
        .route("/admin/members/:email", axum::routing::delete(revoke_member))
}

/// The signed-in admin's verified email, or an error.
///
/// Checked against `identities`, never `users.email`: a user can type any
/// address into their profile, but an identity row's email was proven by
/// Google or by an emailed code. No bearer, or an expired one, is a 401 so the
/// browser refreshes and retries; a valid user who is not an admin gets the same
/// 404 as a route that does not exist.
pub(crate) async fn authorise(state: &AppState, headers: &HeaderMap) -> ApiResult<String> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")))
        .ok_or(ApiError::Unauthorized)?;
    let claims = state
        .keys
        .verify_access(token.trim())
        .map_err(|_| ApiError::Unauthorized)?;
    let emails: Vec<String> = sqlx::query_scalar(
        "SELECT lower(email) FROM identities
          WHERE user_id = $1 AND email IS NOT NULL AND verified_at IS NOT NULL",
    )
    .bind(claims.sub)
    .fetch_all(&state.db)
    .await?;
    if let Some(email) = emails
        .iter()
        .find(|email| state.admin_emails.contains(*email))
    {
        return Ok(email.clone());
    }
    let invited: Option<String> = sqlx::query_scalar(
        "SELECT lower(email) FROM admin_members
          WHERE revoked_at IS NULL AND lower(email) = ANY($1)
          LIMIT 1",
    )
    .bind(&emails)
    .fetch_optional(&state.db)
    .await?;
    invited.ok_or(ApiError::NotFound)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub users: i64,
    pub orders_total: i64,
    pub orders_delivered: i64,
    pub orders_refunded: i64,
    pub orders_open: i64,
    pub orders_review_required: i64,
    pub topups_succeeded: i64,
    pub topups_pending: i64,
    /// What users could spend right now. A liability, so it is reported as a
    /// positive number owed rather than the negative the ledger stores.
    pub user_balances_ngn: String,
    /// Naira taken and not yet spent — the float behind those balances.
    pub float_ngn: String,
    /// Recognised on delivery, never on purchase.
    pub revenue_ngn: String,
    /// Reserved against orders still in flight.
    pub pending_ngn: String,
    /// What the supplier charged us, in the supplier's unit. Not a ledger
    /// figure: no leg books cost of goods yet (NUMBERS.md §7).
    pub supplier_cost: String,
    pub catalogue_products: i64,
    pub catalogue_in_stock: i64,
    pub oldest_open_age_seconds: Option<i64>,
    pub catalogue_synced_at: Option<String>,
    pub operator_refunds_last24h: i64,
    pub last_provider_error_category: Option<String>,
    pub fivesim_enabled: bool,
    pub smspool_enabled: bool,
}

async fn overview(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Overview>> {
    authorise(&state, &headers).await?;

    let row: (i64, i64, i64, i64, i64, i64, i64, i64, Decimal, Decimal, Decimal, Decimal, Decimal, i64, i64) =
        sqlx::query_as(
            "SELECT
               (SELECT count(*) FROM users),
               (SELECT count(*) FROM number_orders),
               (SELECT count(*) FROM number_orders WHERE status = 'delivered'),
               (SELECT count(*) FROM number_orders WHERE status IN ('expired','cancelled','failed')),
               (SELECT count(*) FROM number_orders WHERE status IN ('reserved','awaiting_code')),
               (SELECT count(*) FROM number_orders WHERE status = 'review_required'),
               (SELECT count(*) FROM ngn_deposits WHERE status = 'succeeded'),
               (SELECT count(*) FROM ngn_deposits WHERE status = 'pending'),
               COALESCE((SELECT -sum(e.amount) FROM ledger_entries e
                          JOIN ledger_accounts a ON a.id = e.account_id
                         WHERE a.kind = 'user_ngn'), 0),
               COALESCE((SELECT sum(e.amount) FROM ledger_entries e
                          JOIN ledger_accounts a ON a.id = e.account_id
                         WHERE a.kind = 'ngn_float'), 0),
               COALESCE((SELECT -sum(e.amount) FROM ledger_entries e
                          JOIN ledger_accounts a ON a.id = e.account_id
                         WHERE a.kind = 'number_revenue'), 0),
               COALESCE((SELECT sum(e.amount) FROM ledger_entries e
                          JOIN ledger_accounts a ON a.id = e.account_id
                         WHERE a.kind = 'number_payable_pending'), 0),
               COALESCE((SELECT sum(pr.provider_cost) FROM number_orders o
                          JOIN number_prices pr ON pr.product_id = o.product_id
                                               AND pr.country_id = o.country_id
                         WHERE o.status = 'delivered'), 0),
               (SELECT count(*) FROM number_products WHERE active),
               (SELECT count(*) FROM number_prices WHERE active AND stock > 0)",
        )
        .fetch_one(&state.db)
        .await?;

    let oldest_open_age_seconds: Option<i64> = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM now() - min(created_at))::bigint
           FROM number_orders
          WHERE status IN ('reserved','awaiting_code','review_required')",
    )
    .fetch_one(&state.db)
    .await?;
    let catalogue_synced_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT max(synced_at) FROM number_prices")
            .fetch_one(&state.db)
            .await?;
    let operator_refunds_last24h: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log
          WHERE action = 'number_refund' AND created_at > now() - interval '24 hours'",
    )
    .fetch_one(&state.db)
    .await?;
    let last_provider_error_category: Option<String> = sqlx::query_scalar(
        "SELECT reconcile_last_error_category FROM number_orders
          WHERE status IN ('reserved','awaiting_code','review_required')
            AND reconcile_last_error_category IS NOT NULL
          ORDER BY reconcile_last_checked_at DESC NULLS LAST, created_at DESC
          LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await?;
    let sell = crate::number_sell::load(&state.db).await?;

    Ok(Json(Overview {
        users: row.0,
        orders_total: row.1,
        orders_delivered: row.2,
        orders_refunded: row.3,
        orders_open: row.4,
        orders_review_required: row.5,
        topups_succeeded: row.6,
        topups_pending: row.7,
        user_balances_ngn: row.8.normalize().to_string(),
        float_ngn: row.9.normalize().to_string(),
        revenue_ngn: row.10.normalize().to_string(),
        pending_ngn: row.11.normalize().to_string(),
        supplier_cost: row.12.normalize().to_string(),
        catalogue_products: row.13,
        catalogue_in_stock: row.14,
        oldest_open_age_seconds,
        catalogue_synced_at: catalogue_synced_at.map(|at| at.to_rfc3339()),
        operator_refunds_last24h,
        last_provider_error_category,
        fivesim_enabled: sell.fivesim_enabled(),
        smspool_enabled: sell.smspool_enabled(),
    }))
}

#[derive(Deserialize)]
pub struct ActivityQuery {
    pub limit: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRow {
    /// `order` or `topup` — one feed, because "what happened" is one question.
    pub kind: String,
    pub id: String,
    pub who: Option<String>,
    pub what: String,
    pub amount_ngn: String,
    pub status: String,
    pub at: String,
}

async fn activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ActivityQuery>,
) -> ApiResult<Json<Vec<ActivityRow>>> {
    authorise(&state, &headers).await?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);

    // Orders and top-ups interleaved by time. Two tables, one feed: an operator
    // asking what happened does not care which table it happened in.
    let rows: Vec<(
        String,
        String,
        Option<String>,
        String,
        Decimal,
        String,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT 'order', o.id::text, u.email,
                    p.name || ' · ' || c.name, o.price_ngn, o.status, o.created_at
               FROM number_orders o
               JOIN users u ON u.id = o.user_id
               JOIN number_products p ON p.id = o.product_id
               JOIN number_countries c ON c.id = o.country_id
             UNION ALL
             SELECT 'topup', d.id::text, u.email,
                    d.provider, d.amount_ngn, d.status, d.created_at
               FROM ngn_deposits d
               JOIN users u ON u.id = d.user_id
             ORDER BY 7 DESC
             LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&state.db)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|(kind, id, who, what, amount, status, at)| ActivityRow {
                kind,
                id,
                who,
                what,
                amount_ngn: amount.normalize().to_string(),
                status,
                at: at.to_rfc3339(),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SellSettingsBody {
    fivesim_enabled: bool,
    smspool_enabled: bool,
    /// Any other supplier, by the name used in `number_offer_sources`.
    /// Omitted suppliers keep whatever they are set to, so an older dashboard
    /// that only knows the two original flags cannot silently switch off a
    /// supplier it has never heard of.
    #[serde(default)]
    providers: std::collections::BTreeMap<String, bool>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
struct SellSettingsResponse {
    fivesim_enabled: bool,
    smspool_enabled: bool,
    providers: std::collections::BTreeMap<String, bool>,
}

/// What every supplier is set to, so the dashboard can show the switches
/// before anyone changes them. Reading needs only an admin sign-in; changing
/// them still needs an operator session.
async fn get_sell_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<SellSettingsResponse>> {
    authorise(&state, &headers).await?;
    let settings = crate::number_sell::load(&state.db).await?;
    Ok(Json(SellSettingsResponse {
        fivesim_enabled: settings.fivesim_enabled(),
        smspool_enabled: settings.smspool_enabled(),
        providers: settings.all().clone(),
    }))
}

async fn put_sell_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SellSettingsBody>,
) -> ApiResult<Json<SellSettingsResponse>> {
    let operator_id = require_operator(&state, &headers).await?;
    let before = crate::number_sell::load(&state.db).await?;

    // Start from what is stored, apply the two legacy flags, then any named
    // supplier. Unknown names are dropped rather than stored: the buy path
    // cannot reach a supplier it has no adapter for, and a row that looks
    // enabled but never sells is worse than no row.
    let mut wanted = before.all().clone();
    wanted.insert("fivesim".into(), body.fivesim_enabled);
    wanted.insert("smspool".into(), body.smspool_enabled);
    for (provider, enabled) in &body.providers {
        if crate::number_sell::KNOWN_PROVIDERS.contains(&provider.as_str()) {
            wanted.insert(provider.clone(), *enabled);
        } else {
            tracing::warn!(%provider, "ignoring unknown supplier in sell settings");
        }
    }
    let wanted = crate::number_sell::SellSettings::from_pairs(wanted);
    if !wanted.any_enabled() {
        return Err(ApiError::LastProvider);
    }
    crate::number_sell::store(&state.db, &wanted).await?;
    insert_audit(
        &state.db,
        operator_id,
        "sell_settings",
        crate::number_sell::AUDIT_TARGET,
        json!({
            "fivesimEnabled": before.fivesim_enabled(),
            "smspoolEnabled": before.smspool_enabled(),
            "providers": before.all()
        }),
        json!({
            "fivesimEnabled": wanted.fivesim_enabled(),
            "smspoolEnabled": wanted.smspool_enabled(),
            "providers": wanted.all()
        }),
    )
    .await?;
    Ok(Json(SellSettingsResponse {
        fivesim_enabled: wanted.fivesim_enabled(),
        smspool_enabled: wanted.smspool_enabled(),
        providers: wanted.all().clone(),
    }))
}

include!("admin_recovery.rs");
include!("admin_routes_tests.rs");
