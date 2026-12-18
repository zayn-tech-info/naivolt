//! Virtual numbers — buy a number, collect its code.
//!
//! The order of operations is the design, and it is the payout reservation
//! (ARCHITECTURE.md §8) applied to a different counterparty:
//!
//! ```text
//! reserve   user_ngn:{u}            +620     (liability shrinks)
//!           number_payable_pending  -620     (owed back if no code arrives)
//!
//! settle    number_payable_pending  +620     (discharged)
//!           number_revenue          -620     (recognised — the code landed)
//!
//! refund    number_payable_pending  +620     (discharged)
//!           user_ngn:{u}            -620     (owed to the user again)
//! ```
//!
//! Naira leaves the spendable balance *before* the supplier is called, under a
//! row lock, so two taps on Buy cannot spend it twice and a crash mid-purchase
//! cannot duplicate it. Revenue is not recognised at purchase: an order that
//! never receives a code was never a sale, and settling early would book revenue
//! we then have to claw back.
//!
//! If the supplier call fails, the reservation is reversed immediately — the
//! user is whole before the request returns.

use crate::error::{ApiError, ApiResult};
use crate::middleware::CurrentUser;
use crate::number_order_transitions::{self, OrderTransition, RefundStatus};
use crate::number_provider::{ActivationLifecycle, PurchaseError, try_next_source};
use crate::payout_routes::{lock_user_ngn_account, platform_account};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use naivolt_core::Asset;
use naivolt_ledger::{AccountKind, JournalKind};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// After offer failover, cancel the supplier that owns the activation — not the
/// cheapest source we tried first.
pub(crate) fn assignment_cancel_provider<'a>(
    winning_offer_provider: Option<&'a str>,
    initial_provider_label: &'a str,
) -> &'a str {
    winning_offer_provider.unwrap_or(initial_provider_label)
}
use std::str::FromStr;
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/numbers/catalog", get(catalog))
        .route("/numbers/offers", get(list_offers))
        .route("/numbers/products", get(products))
        .route("/numbers/products/:slug/countries", get(product_countries))
        .route("/numbers/orders", post(create_order).get(list_orders))
        .route("/numbers/orders/:id", get(get_order))
        .route("/numbers/orders/:id/cancel", post(cancel_order))
}

// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogProduct {
    pub slug: String,
    pub name: String,
    pub countries: Vec<CatalogCountry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogCountry {
    pub code: String,
    pub name: String,
    pub dial_code: String,
    pub price_ngn: String,
    pub in_stock: bool,
}

/// The curated shortlist, fully expanded.
///
/// Deliberately not the whole catalogue any more. The sync discovers ~1,000
/// products across 153 countries, and the cross product is ~75,000 rows — a
/// payload no phone should be asked to parse to render a picker. This stays
/// capped at the products someone chose to feature, and `/numbers/products`
/// plus `/numbers/products/{slug}/countries` serve the rest on demand.
async fn catalog(State(state): State<AppState>) -> ApiResult<Json<Vec<CatalogProduct>>> {
    let rows: Vec<(String, String, i32, String, String, String, Decimal, i32)> = sqlx::query_as(
        "SELECT p.slug, p.name, p.sort_order,
                c.code, c.name, c.dial_code,
                pr.price_ngn, pr.stock
           FROM number_prices pr
           JOIN number_products  p ON p.id = pr.product_id
           JOIN number_countries c ON c.id = pr.country_id
          WHERE pr.active AND p.active AND c.active
            AND p.sort_order < 500 AND c.sort_order < 500
          ORDER BY p.sort_order, p.name, c.sort_order, c.name",
    )
    .fetch_all(&state.db)
    .await?;

    let mut products: Vec<CatalogProduct> = Vec::new();
    for (slug, name, _sort, code, country_name, dial_code, price_ngn, stock) in rows {
        let country = CatalogCountry {
            code,
            name: country_name,
            dial_code,
            price_ngn: price_ngn.normalize().to_string(),
            // Stock is whatever the last sync saw. It is a hint for ordering the
            // list, not a promise — the supplier can sell out between the sync
            // and the purchase, which is why `buy` has its own out-of-stock path.
            in_stock: stock > 0,
        };

        match products.last_mut() {
            Some(last) if last.slug == slug => last.countries.push(country),
            _ => products.push(CatalogProduct {
                slug,
                name,
                countries: vec![country],
            }),
        }
    }

    Ok(Json(products))
}

const LOW_SUCCESS_WARNING: &str =
    "This option currently has a low verification success rate. We recommend choosing an option with a higher success rate.";

#[derive(Deserialize)]
pub struct OfferQuery {
    pub product: String,
    pub country: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferResponse {
    pub id: Uuid,
    pub product_slug: String,
    pub product_name: String,
    pub country_code: String,
    pub country_name: String,
    pub dial_code: String,
    pub price_ngn: String,
    pub in_stock: bool,
    pub quantity: i32,
    pub success_rate: String,
    pub success_fetched_at: String,
    pub recommended: bool,
    pub low_success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_success_warning: Option<String>,
}

async fn list_offers(
    State(state): State<AppState>,
    Query(query): Query<OfferQuery>,
) -> ApiResult<Json<Vec<OfferResponse>>> {
    let product = query.product.trim().to_lowercase();
    if product.is_empty() {
        return Err(ApiError::BadRequest("Pick a platform.".into()));
    }
    let exists: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM number_products WHERE slug = $1 AND active",
    )
    .bind(&product)
    .fetch_optional(&state.db)
    .await?;
    if exists.is_none() {
        return Err(ApiError::BadRequest("We don't sell numbers for that app.".into()));
    }

    let country = query
        .country
        .as_deref()
        .map(|c| c.trim().to_uppercase())
        .filter(|c| !c.is_empty());

    let providers: Vec<String> = crate::number_sell::load(&state.db)
        .await?
        .source_providers(!state.funding.is_live())
        .into_iter()
        .map(str::to_string)
        .collect();

    let rows: Vec<(
        Uuid,
        String,
        String,
        String,
        String,
        String,
        Decimal,
        i32,
        Decimal,
        DateTime<Utc>,
    )> = sqlx::query_as(
        // The cheap operators for an app and country are the ones that hand
        // over a number and never deliver a code, so only the dearest tier is
        // listed — `$4` of the top price, per app and country. Comparing
        // against the dearest option rather than a fixed naira figure keeps it
        // meaningful across countries, and means a country can never empty:
        // the dearest option always clears its own floor.
        "WITH listed AS (
            SELECT o.id, p.slug, p.name AS product_name, c.code, c.name AS country_name,
                   c.dial_code, o.price_ngn, SUM(s.stock)::int AS stock,
                   o.success_rate, o.success_fetched_at, o.product_id, o.country_id
              FROM number_offers o
              JOIN number_products p ON p.id = o.product_id
              JOIN number_countries c ON c.id = o.country_id
              JOIN number_offer_sources s ON s.offer_id = o.id
             WHERE p.slug = $1 AND o.active AND s.stock > 0
               AND o.success_rate > 0 AND s.provider_success_rate > 0
               AND s.provider = ANY($3::text[])
               AND ($2::text IS NULL OR c.code = $2)
               -- Per-app floor on supplier cost. Set for an app whose stock is
               -- uniformly cheap, where the dearest tier is still bad stock.
               -- A floor we cannot check in its own currency excludes the row
               -- rather than trusting it.
               AND (p.min_provider_cost_usd = 0
                    OR (s.provider_cost_currency = 'USD'
                        AND s.provider_cost >= p.min_provider_cost_usd))
             GROUP BY o.id, p.slug, p.name, c.code, c.name, c.dial_code,
                      o.price_ngn, o.success_rate, o.success_fetched_at,
                      o.product_id, o.country_id
            HAVING SUM(s.stock) > 0
         ), tiered AS (
            SELECT listed.*,
                   max(price_ngn) OVER (PARTITION BY product_id, country_id) AS top_price
              FROM listed
         )
         SELECT id, slug, product_name, code, country_name, dial_code,
                price_ngn, stock, success_rate, success_fetched_at
           FROM tiered
          WHERE price_ngn >= top_price * $4::numeric
          ORDER BY success_rate DESC, price_ngn ASC, stock DESC
          LIMIT 200",
    )
    .bind(&product)
    .bind(country.as_deref())
    .bind(&providers)
    .bind(state.numbers_min_price_fraction)
    .fetch_all(&state.db)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for (i, row) in rows.into_iter().enumerate() {
        let (
            id,
            product_slug,
            product_name,
            country_code,
            country_name,
            dial_code,
            price_ngn,
            quantity,
            success_rate,
            success_fetched_at,
        ) = row;
        let low_success = success_rate < Decimal::from(40);
        // The badge means "we think this one works", so it cannot sit on a row
        // the same response is warning about. It was assigned by position
        // alone, which put the pick on a 4.76% Facebook number for as long as
        // that was the only row the price floor left standing. Better to badge
        // nothing than to recommend stock we are warning about.
        let recommended = i == 0 && !low_success;
        out.push(OfferResponse {
            id,
            product_slug,
            product_name,
            country_code,
            country_name,
            dial_code,
            price_ngn: price_ngn.normalize().to_string(),
            in_stock: true,
            quantity,
            success_rate: success_rate.normalize().to_string(),
            success_fetched_at: success_fetched_at.to_rfc3339(),
            recommended,
            low_success,
            low_success_warning: low_success.then(|| LOW_SUCCESS_WARNING.to_owned()),
        });
    }
    Ok(Json(out))
}

// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ProductQuery {
    /// Free text against the product name. Absent means "the popular ones".
    pub q: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSummary {
    pub slug: String,
    pub name: String,
    /// Cheapest country currently in stock, which is what a list wants to show.
    pub from_price_ngn: Option<String>,
    /// How many countries have it right now — the difference between "rare" and
    /// "everywhere", and the only honest way to order a list this long.
    pub country_count: i64,
}

/// Search the catalogue.
///
/// A thousand products cannot be a dropdown, and a phone cannot hold the cross
/// product. This returns a page of them, ordered by curation first and then by
/// how widely available they are.
async fn products(
    State(state): State<AppState>,
    Query(query): Query<ProductQuery>,
) -> ApiResult<Json<Vec<ProductSummary>>> {
    let limit = query.limit.unwrap_or(60).clamp(1, 200);
    let search = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| format!("%{}%", q.to_lowercase()));

    let providers: Vec<String> = crate::number_sell::load(&state.db)
        .await?
        .source_providers(!state.funding.is_live())
        .into_iter()
        .map(str::to_string)
        .collect();

    let rows: Vec<(String, String, Option<Decimal>, i64)> = sqlx::query_as(
        // "from NGN x" has to be a price someone can actually pay, so this
        // applies the same two floors the shop does. Without that the grid
        // advertises a cheap country that the offers list no longer sells.
        "WITH sellable AS (
            SELECT o.id, o.product_id, o.country_id, o.price_ngn
              FROM number_offers o
              JOIN number_products p ON p.id = o.product_id AND p.active
              JOIN number_offer_sources s ON s.offer_id = o.id
              JOIN number_countries c ON c.id = o.country_id AND c.active
             WHERE o.active AND s.stock > 0 AND o.success_rate > 0
               AND s.provider_success_rate > 0
               AND s.provider = ANY($3::text[])
               AND (p.min_provider_cost_usd = 0
                    OR (s.provider_cost_currency = 'USD'
                        AND s.provider_cost >= p.min_provider_cost_usd))
             GROUP BY o.id, o.product_id, o.country_id, o.price_ngn
         ), tiered AS (
            SELECT sellable.*,
                   max(price_ngn) OVER (PARTITION BY product_id, country_id) AS top_price
              FROM sellable
         )
         SELECT p.slug, p.name, min(t.price_ngn), count(DISTINCT t.country_id)
           FROM number_products p
           JOIN tiered t ON t.product_id = p.id
            AND t.price_ngn >= t.top_price * $4::numeric
          WHERE p.active
            AND ($1::text IS NULL OR lower(p.name) LIKE $1 OR p.slug LIKE $1)
          GROUP BY p.id, p.slug, p.name, p.sort_order
          ORDER BY p.sort_order, count(DISTINCT t.country_id) DESC, p.name
          LIMIT $2",
    )
    .bind(search.as_deref())
    .bind(limit)
    .bind(&providers)
    .bind(state.numbers_min_price_fraction)
    .fetch_all(&state.db)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|(slug, name, from, count)| ProductSummary {
                slug,
                name,
                from_price_ngn: from.map(|p| p.normalize().to_string()),
                country_count: count,
            })
            .collect(),
    ))
}

/// Where one product can be bought, cheapest first.
///
/// Only what is in stock: a country listed at a price you cannot buy at is worse
/// than a country not listed, because the failure arrives after the tap.
async fn product_countries(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> ApiResult<Json<Vec<CatalogCountry>>> {
    let rows: Vec<(String, String, String, Decimal, i32)> = sqlx::query_as(
        "SELECT c.code, c.name, c.dial_code, pr.price_ngn, pr.stock
           FROM number_prices pr
           JOIN number_products  p ON p.id = pr.product_id
           JOIN number_countries c ON c.id = pr.country_id
          WHERE p.slug = $1 AND pr.active AND p.active AND c.active AND pr.stock > 0
          ORDER BY pr.price_ngn, c.sort_order, c.name
          LIMIT 200",
    )
    .bind(slug.trim().to_lowercase())
    .fetch_all(&state.db)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|(code, name, dial_code, price_ngn, stock)| CatalogCountry {
                code,
                name,
                dial_code,
                price_ngn: price_ngn.normalize().to_string(),
                in_stock: stock > 0,
            })
            .collect(),
    ))
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrderBody {
    #[serde(default)]
    pub offer_id: Option<Uuid>,
    #[serde(default)]
    pub product_slug: String,
    #[serde(default)]
    pub country_code: String,
    /// What the client last showed the user. Required on the offerId path.
    pub expected_price_ngn: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageResponse {
    pub sender: Option<String>,
    pub text: String,
    pub code: Option<String>,
    pub received_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderResponse {
    pub id: Uuid,
    pub reference: String,
    pub product: String,
    pub country: String,
    pub country_code: String,
    pub price_ngn: String,
    pub status: String,
    pub phone_number: Option<String>,
    pub code: Option<String>,
    pub expires_at: Option<String>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<Uuid>,
    pub activation_open: bool,
    pub cancellable: bool,
    /// Everything the number received. Empty on the list endpoint, which would
    /// otherwise fetch an inbox per row to render a summary nobody reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<MessageResponse>,
}

async fn create_order(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Json(body): Json<CreateOrderBody>,
) -> ApiResult<Json<OrderResponse>> {
    // One key per intent, reused across retries. Without it there is a path that
    // spends a user's balance twice on a flaky connection.
    let idempotency_key = headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Idempotency-Key header is required".into()))?;
    let idempotency_key = Uuid::parse_str(idempotency_key)
        .map_err(|_| ApiError::BadRequest("Idempotency-Key must be a UUID".into()))?;

    let expected_price_ngn = body
        .expected_price_ngn
        .as_deref()
        .map(|value| Decimal::from_str(value.trim()))
        .transpose()
        .map_err(|_| ApiError::BadRequest("That expected price isn't a number.".into()))?;
    // Real money in, invented numbers out — refuse before touching the ledger.
    // These depend only on how the process is configured, so they belong ahead
    // of the transaction: the answer cannot change inside it, and refusing here
    // means the "not on sale" case never opens one at all.
    if state.funding.is_live() && !state.numbers.primary.is_live() && body.offer_id.is_none() {
        return Err(ApiError::ServiceUnavailable(
            "Numbers aren't on sale yet. Nothing has been charged.".into(),
        ));
    }
    if !state.numbers.is_live() && state.funding.is_live() {
        return Err(ApiError::ServiceUnavailable(
            "Numbers aren't on sale yet. Nothing has been charged.".into(),
        ));
    }

    // --- Reserve, under a row lock -------------------------------------------
    let mut tx = state.db.begin().await.map_err(anyhow::Error::from)?;

    let ngn_account_id = lock_user_ngn_account(&mut tx, user.id).await?;

    let existing: Option<(Uuid, String, String, Option<Decimal>, bool, Option<Uuid>)> = sqlx::query_as(
        "SELECT o.id, p.slug, c.code, o.expected_price_ngn, o.idempotency_payload_complete, o.offer_id
           FROM number_orders o
           JOIN number_products p ON p.id = o.product_id
           JOIN number_countries c ON c.id = o.country_id
           LEFT JOIN ledger_journals j ON j.id = o.reserved_journal_id
          WHERE o.user_id = $1
            AND (o.idempotency_key = $2
                 OR (o.idempotency_key IS NULL AND j.idempotency_key = $3))
          LIMIT 1",
    )
    .bind(user.id)
    .bind(idempotency_key)
    .bind(idempotency_key.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(anyhow::Error::from)?;

    if let Some((id, stored_product, stored_country, stored_expected, complete, stored_offer)) =
        existing
    {
        let same = if let Some(offer_id) = body.offer_id {
            stored_offer == Some(offer_id)
                && (!complete || stored_expected == expected_price_ngn)
        } else {
            stored_product == body.product_slug.trim().to_lowercase()
                && stored_country == body.country_code.trim().to_uppercase()
                && (!complete || stored_expected == expected_price_ngn)
        };
        if !same {
            // Every refusal below hands the connection back explicitly.
            // Dropping an open `tx` only *queues* the ROLLBACK in sqlx: the
            // connection returns to the pool still "idle in transaction",
            // holding its locks until something else happens to acquire it.
            tx.rollback().await.ok();
            return Err(ApiError::Conflict(
                "That Idempotency-Key belongs to a different number purchase.".into(),
            ));
        }
        tx.commit().await.map_err(anyhow::Error::from)?;
        return load_order(&state, user.id, id).await.map(Json);
    }

    let mut offer_sources: Vec<(String, String, String, String)> = Vec::new();
    let (product_id, country_id, price_ngn, provider_product, provider_country, provider_label, offer_id) =
        if let Some(offer_id) = body.offer_id {
            let expected = expected_price_ngn.ok_or_else(|| {
                ApiError::BadRequest("Send the price you were shown.".into())
            })?;
            let row: Option<(Uuid, Uuid, Decimal, i32, bool)> = sqlx::query_as(
                "SELECT product_id, country_id, price_ngn, quantity, active
                   FROM number_offers WHERE id = $1",
            )
            .bind(offer_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((product_id, country_id, price_ngn, quantity, active)) = row else {
                tx.rollback().await.ok();
                return Err(ApiError::NotFound);
            };
            if !active || quantity <= 0 {
                tx.rollback().await.ok();
                return Err(ApiError::Conflict(
                    "That option is no longer available. Refresh and pick again.".into(),
                ));
            }
            if price_ngn > expected {
                tx.rollback().await.ok();
                return Err(ApiError::PriceMoved {
                    price_ngn: price_ngn.normalize().to_string(),
                });
            }
            // The same price floor the listing applies. Enforced again here so
            // a stale page cannot buy a cheap tier that is no longer shown —
            // hiding a number that does not deliver is worth nothing if the
            // order still goes through.
            let top_price: Option<Decimal> = sqlx::query_scalar(
                "SELECT max(o.price_ngn)
                   FROM number_offers o
                   JOIN number_offer_sources s ON s.offer_id = o.id
                  WHERE o.product_id = $1 AND o.country_id = $2
                    AND o.active AND s.stock > 0",
            )
            .bind(product_id)
            .bind(country_id)
            .fetch_one(&mut *tx)
            .await?;
            if let Some(top_price) = top_price {
                if price_ngn < top_price * state.numbers_min_price_fraction {
                    tx.rollback().await.ok();
                    return Err(ApiError::Conflict(
                        "That option is no longer available. Refresh and pick again.".into(),
                    ));
                }
            }
            // Best-delivering source first, cost only as a tiebreak. Ordering
            // by cost alone is what sent every buy through dead cheap stock.
            offer_sources = sqlx::query_as(&crate::number_aggregator::ranked_sources_sql())
                .bind(offer_id)
                .bind(
                    crate::number_sell::load(&state.db)
                        .await?
                        .source_providers(!state.funding.is_live())
                        .into_iter()
                        .map(str::to_string)
                        .collect::<Vec<_>>(),
                )
                .bind(Decimal::from(crate::number_aggregator::PRIOR_WEIGHT))
                .bind(crate::number_aggregator::WINDOW_DAYS as i32)
                .fetch_all(&mut *tx)
                .await?;
            if offer_sources.is_empty() {
                tx.rollback().await.ok();
                return Err(ApiError::Conflict(
                    "That option is no longer available. Refresh and pick again.".into(),
                ));
            }
            let (provider, provider_country, provider_product, _) = offer_sources[0].clone();
            (
                product_id,
                country_id,
                price_ngn,
                provider_product,
                provider_country,
                provider,
                Some(offer_id),
            )
        } else {
            let (product_id, _product_name, provider_product): (Uuid, String, String) = sqlx::query_as(
                "SELECT id, name, provider_product FROM number_products WHERE slug = $1 AND active",
            )
            .bind(body.product_slug.trim().to_lowercase())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::BadRequest("We don't sell numbers for that app.".into()))?;

            let (country_id, _country_name, provider_country): (Uuid, String, String) = sqlx::query_as(
                "SELECT id, name, provider_country FROM number_countries WHERE code = $1 AND active",
            )
            .bind(body.country_code.trim().to_uppercase())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::BadRequest("We don't sell numbers in that country.".into()))?;

            let price_ngn: Decimal = sqlx::query_scalar(
                "SELECT price_ngn FROM number_prices
                  WHERE product_id = $1 AND country_id = $2 AND active",
            )
            .bind(product_id)
            .bind(country_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                ApiError::BadRequest("That app isn't available in that country yet.".into())
            })?;
            if let Some(expected) = expected_price_ngn {
                if price_ngn > expected {
                    tx.rollback().await.ok();
                    return Err(ApiError::PriceMoved {
                        price_ngn: price_ngn.normalize().to_string(),
                    });
                }
            }
            let provider_label = if state.numbers.primary.is_live() {
                "5sim"
            } else {
                "stub"
            };
            if !crate::number_sell::load(&state.db)
                .await?
                .allows_live_fivesim_catalog(state.numbers.primary.is_live())
            {
                tx.rollback().await.ok();
                return Err(ApiError::Conflict(
                    "That option is no longer available. Refresh and pick again.".into(),
                ));
            }
            (
                product_id,
                country_id,
                price_ngn,
                provider_product,
                provider_country,
                provider_label.to_string(),
                None,
            )
        };

    // Catalogue buy always hits `primary`. Live Paystack plus a stub primary
    // (even if SMSPool is configured) must not sell a fake number.
    if state.funding.is_live() {
        offer_sources.retain(|(provider, ..)| provider.as_str() != "stub");
        if offer_id.is_some() && offer_sources.is_empty() {
            tx.rollback().await.ok();
            return Err(ApiError::ServiceUnavailable(
                "Numbers aren't on sale yet. Nothing has been charged.".into(),
            ));
        }
    }

    let raw_balance: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0) FROM ledger_entries WHERE account_id = $1",
    )
    .bind(ngn_account_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(anyhow::Error::from)?;

    if price_ngn > AccountKind::UserNgn.user_facing_balance(raw_balance) {
        tx.rollback().await.ok();
        return Err(ApiError::InsufficientBalance);
    }

    let pending_account_id = platform_account(&mut tx, AccountKind::NumberPayablePending).await?;
    let reference = format!(
        "NVNO-{}",
        &Uuid::new_v4().simple().to_string()[..10].to_uppercase()
    );

    // Until the closing migration, keep writing the raw UUID understood by
    // the previous API binary. Once 0015 makes the order key required, every
    // serving process is known to understand user-scoped reservation keys.
    let order_keys_required: bool = sqlx::query_scalar(
        "SELECT attnotnull
           FROM pg_attribute
          WHERE attrelid = 'number_orders'::regclass
            AND attname = 'idempotency_key'
            AND NOT attisdropped",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(anyhow::Error::from)?;
    let reservation_key = if order_keys_required {
        format!("number-reserve:{}:{idempotency_key}", user.id)
    } else {
        idempotency_key.to_string()
    };

    let journal = naivolt_ledger::journal::JournalBuilder::new(
        JournalKind::NumberReserve,
        reference.clone(),
        reservation_key,
    )
    .entry(ngn_account_id, AccountKind::UserNgn, Asset::Ngn, price_ngn)
    .entry(
        pending_account_id,
        AccountKind::NumberPayablePending,
        Asset::Ngn,
        -price_ngn,
    )
    .metadata(serde_json::json!({
        "product": body.product_slug,
        "country": body.country_code,
    }))
    .build()
    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;

    let outcome = journal
        .post(&mut tx)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;

    let (order_id, _created_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO number_orders
           (user_id, product_id, country_id, price_ngn, provider, status, reference,
            reserved_journal_id, idempotency_key, expected_price_ngn,
            idempotency_payload_complete, reconciliation_payload_complete, reconcile_next_at, offer_id)
         VALUES ($1, $2, $3, $4, $5, 'reserved', $6, $7, $8, $9, true, true, now() + interval '5 seconds', $10)
         RETURNING id, created_at",
    )
    .bind(user.id)
    .bind(product_id)
    .bind(country_id)
    .bind(price_ngn)
    .bind(&provider_label)
    .bind(&reference)
    .bind(outcome.journal_id())
    .bind(idempotency_key)
    .bind(expected_price_ngn)
    .bind(offer_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(anyhow::Error::from)?;

    tx.commit().await.map_err(anyhow::Error::from)?;

    let claim_token = Uuid::new_v4();
    let claimed = sqlx::query(
        "UPDATE number_orders SET provider_purchase_started_at = now(),
                reconcile_claim_token = $2, reconcile_claimed_until = now() + interval '60 seconds', updated_at = now()
          WHERE id = $1 AND status = 'reserved' AND provider_purchase_started_at IS NULL
            AND (reconcile_claimed_until IS NULL OR reconcile_claimed_until < now())")
        .bind(order_id).bind(claim_token).execute(&state.db).await?;
    if claimed.rows_affected() != 1 {
        return load_order(&state, user.id, order_id).await.map(Json);
    }

    let (activation, purchase_provider) = if offer_id.is_some() {
        let mut last_reject: Option<ApiError> = None;
        let mut won = None;
        for (provider, country, product, operator) in &offer_sources {
            match state
                .numbers
                .buy_source(provider, country, product, operator)
                .await
            {
                Ok(activation) => {
                    // Pin the exact SKU, not just the supplier. Reliability is
                    // an operator-level fact: "fivesim" says nothing about
                    // which of its operators actually delivers an SMS.
                    sqlx::query(
                        "UPDATE number_orders
                            SET provider = $2, source_country = $3,
                                source_product = $4, source_operator = $5
                          WHERE id = $1",
                    )
                    .bind(order_id)
                    .bind(provider)
                    .bind(country)
                    .bind(product)
                    .bind(operator)
                    .execute(&state.db)
                    .await?;
                    won = Some((provider.clone(), activation));
                    break;
                }
                Err(PurchaseError::Rejected(err)) => {
                    if err.to_string().contains("out of stock") {
                        sqlx::query(
                            "UPDATE number_offer_sources SET stock = 0, synced_at = now()
                              WHERE offer_id = $1 AND provider = $2 AND provider_country = $3
                                AND provider_product = $4 AND provider_operator = $5",
                        )
                        .bind(offer_id)
                        .bind(provider)
                        .bind(country)
                        .bind(product)
                        .bind(operator)
                        .execute(&state.db)
                        .await
                        .ok();
                    }
                    if try_next_source(&err) {
                        last_reject = Some(err);
                        continue;
                    }
                    number_order_transitions::apply_claimed(
                        &state.db,
                        order_id,
                        claim_token,
                        OrderTransition::Refund {
                            status: RefundStatus::Failed,
                            reason: "supplier_rejected".into(),
                        },
                    )
                    .await?;
                    return Err(err);
                }
                Err(PurchaseError::Ambiguous) => {
                    crate::number_reconciler::mark_review_required(
                        &state.db,
                        order_id,
                        claim_token,
                        "purchase_outcome_unknown",
                    )
                    .await?;
                    return load_order(&state, user.id, order_id).await.map(Json);
                }
            }
        }
        match won {
            Some((provider, activation)) => (activation, provider),
            None => {
                number_order_transitions::apply_claimed(
                    &state.db,
                    order_id,
                    claim_token,
                    OrderTransition::Refund {
                        status: RefundStatus::Failed,
                        reason: "supplier_rejected".into(),
                    },
                )
                .await?;
                return Err(last_reject.unwrap_or_else(|| {
                    ApiError::Conflict(
                        "That option is no longer available. Refresh and pick again.".into(),
                    )
                }));
            }
        }
    } else {
        match state
            .numbers
            .buy(&provider_country, &provider_product)
            .await
        {
            Ok(activation) => (activation, provider_label.clone()),
            Err(PurchaseError::Rejected(err)) => {
                number_order_transitions::apply_claimed(
                    &state.db,
                    order_id,
                    claim_token,
                    OrderTransition::Refund {
                        status: RefundStatus::Failed,
                        reason: "supplier_rejected".into(),
                    },
                )
                .await?;
                return Err(err);
            }
            Err(PurchaseError::Ambiguous) => {
                crate::number_reconciler::mark_review_required(
                    &state.db,
                    order_id,
                    claim_token,
                    "purchase_outcome_unknown",
                )
                .await?;
                return load_order(&state, user.id, order_id).await.map(Json);
            }
        }
    };

    let assigned = sqlx::query(
        "UPDATE number_orders
            SET status = 'awaiting_code', provider_order_id = $2, phone_number = $3,
                provider_cost = $4, provider_cost_currency = $5,
                expires_at = COALESCE($6, now() + interval '15 minutes'),
                activation_open = true,
                reconcile_next_at = now() + interval '10 seconds',
                reconcile_claim_token = NULL, reconcile_claimed_until = NULL,
                updated_at = now()
          WHERE id = $1 AND status = 'reserved' AND reconcile_claim_token = $7 AND reconcile_claimed_until > now()",
    )
    .bind(order_id)
    .bind(&activation.provider_order_id)
    .bind(&activation.phone)
    .bind(activation.cost)
    .bind(activation.cost_currency.as_deref())
    .bind(activation.expires_at)
    .bind(claim_token)
    .execute(&state.db)
    .await?;

    if assigned.rows_affected() != 1 {
        if state.numbers.is_live() {
            let _ = state
                .numbers
                .cancel_for(&purchase_provider, &activation.provider_order_id)
                .await;
        }
        return load_order(&state, user.id, order_id).await.map(Json);
    }

    load_order(&state, user.id, order_id).await.map(Json)
}

// ---------------------------------------------------------------------------

async fn list_orders(
    State(state): State<AppState>,
    user: CurrentUser,
) -> ApiResult<Json<Vec<OrderResponse>>> {
    let rows: Vec<OrderRow> = sqlx::query_as(&format!(
        "SELECT {ORDER_COLUMNS} {ORDER_FROM}
          WHERE o.user_id = $1
          ORDER BY o.created_at DESC
          LIMIT 50"
    ))
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;

    Ok(Json(rows.into_iter().map(into_response).collect()))
}

/// Reads the stored order. While the number is still live, also ask the
/// supplier so the inbox is not stuck waiting on the reconciler backoff.
async fn get_order(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<OrderResponse>> {
    pull_inbox_from_provider(&state, user.id, id).await;
    load_order(&state, user.id, id).await.map(Json)
}

async fn pull_inbox_from_provider(state: &AppState, user_id: Uuid, id: Uuid) {
    if !state.numbers.is_live() {
        return;
    }
    let row: Option<(String, Option<String>, String)> = match sqlx::query_as(
        "SELECT status, provider_order_id, provider
           FROM number_orders WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(&state.db)
    .await
    {
        Ok(row) => row,
        Err(_) => return,
    };
    let Some((status, Some(provider_order_id), provider)) = row else {
        return;
    };
    if !matches!(status.as_str(), "reserved" | "awaiting_code") {
        return;
    }
    let Ok(check) = state.numbers.check_for(&provider, &provider_order_id).await else {
        return;
    };
    let _ = number_order_transitions::apply_check(&state.db, id, None, check).await;
}

/// Give a number back before its twenty minutes are up.
///
/// Without this, a user watching a number that will plainly never receive
/// anything waits out the full hold to get their money back. The refund is the
/// same one expiry performs — the reservation reverses, so no rounding step or
/// double refund can leave anyone short.
///
/// A code that already arrived is not cancellable. The order was fulfilled, the
/// money is revenue, and the number is spent.
async fn cancel_order(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<OrderResponse>> {
    let row: Option<(String, Option<String>, Option<String>, i64, String)> = sqlx::query_as(
        "SELECT o.status, o.provider_order_id, o.sms_code,
                (SELECT count(*) FROM number_messages m WHERE m.order_id = o.id),
                o.provider
           FROM number_orders o WHERE o.id = $1 AND o.user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;

    let (status, provider_order_id, sms_code, message_count, provider) =
        row.ok_or(ApiError::NotFound)?;
    if status == "review_required" {
        // Spec 0003 AC-11: cancellation leaves review_required unchanged.
        return load_order(&state, user.id, id).await.map(Json);
    }
    let locally_cancellable = matches!(status.as_str(), "reserved" | "awaiting_code")
        && sms_code.as_deref().map(str::trim).unwrap_or("").is_empty()
        && message_count == 0;

    if !locally_cancellable {
        if matches!(status.as_str(), "reserved" | "awaiting_code") {
            if let Some(provider_order_id) = provider_order_id.as_deref() {
                if let Ok(check) = state.numbers.check_for(&provider, provider_order_id).await {
                    let _ = number_order_transitions::apply_check(&state.db, id, None, check).await;
                }
            }
        }
        return Err(ApiError::Conflict(
            "That number already received a message, so it can't be cancelled.".into(),
        ));
    }

    let Some(claim) = crate::number_reconciler::try_claim_order(&state.db, id).await? else {
        return Err(ApiError::Conflict(
            "That number is already being updated. Try again in a moment.".into(),
        ));
    };

    let Some(provider_order_id) = provider_order_id else {
        number_order_transitions::apply_claimed(
            &state.db,
            id,
            claim,
            OrderTransition::Refund {
                status: RefundStatus::Cancelled,
                reason: "cancelled".into(),
            },
        )
        .await?;
        return load_order(&state, user.id, id).await.map(Json);
    };

    match state.numbers.check_for(&provider, &provider_order_id).await {
        Ok(check) if !check.messages.is_empty() => {
            number_order_transitions::apply_check(&state.db, id, Some(claim), check).await?;
            return Err(ApiError::Conflict(
                "That number already received a message, so it can't be cancelled.".into(),
            ));
        }
        Ok(check) if check.lifecycle == ActivationLifecycle::Closed => {
            number_order_transitions::apply_check(&state.db, id, Some(claim), check).await?;
            return load_order(&state, user.id, id).await.map(Json);
        }
        Ok(_) => {
            if state.numbers.is_live() {
                if let Err(error) = state.numbers.cancel_for(&provider, &provider_order_id).await
                {
                    tracing::warn!(order = %id, error = %error, "supplier refused cancel");
                    sqlx::query(
                        "UPDATE number_orders SET reconcile_claim_token=NULL, reconcile_claimed_until=NULL, updated_at=now()
                          WHERE id=$1 AND reconcile_claim_token=$2",
                    )
                    .bind(id)
                    .bind(claim)
                    .execute(&state.db)
                    .await?;
                    return Err(ApiError::ServiceUnavailable(
                        "That number can't be released just yet — try again in a moment.".into(),
                    ));
                }
            }
        }
        Err(_) => {
            sqlx::query(
                "UPDATE number_orders SET reconcile_claim_token=NULL, reconcile_claimed_until=NULL, updated_at=now()
                  WHERE id=$1 AND reconcile_claim_token=$2",
            )
            .bind(id)
            .bind(claim)
            .execute(&state.db)
            .await?;
            return Err(ApiError::ServiceUnavailable(
                "We couldn't check that number just now.".into(),
            ));
        }
    }

    number_order_transitions::apply_claimed(
        &state.db,
        id,
        claim,
        OrderTransition::Refund {
            status: RefundStatus::Cancelled,
            reason: "cancelled".into(),
        },
    )
    .await?;
    load_order(&state, user.id, id).await.map(Json)
}

/// The columns every order response is built from, and the joins they need.
/// Shared so the list and the single read cannot drift apart.
const ORDER_COLUMNS: &str = "o.id, o.reference, p.name, c.name, c.code, o.price_ngn, \
                             o.status, o.phone_number, o.sms_code, o.expires_at, o.created_at, o.offer_id, \
                             o.activation_open, EXISTS(SELECT 1 FROM number_messages m WHERE m.order_id = o.id)";

const ORDER_FROM: &str = "FROM number_orders o \
                          JOIN number_products  p ON p.id = o.product_id \
                          JOIN number_countries c ON c.id = o.country_id";

type OrderRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Decimal,
    String,
    Option<String>,
    Option<String>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
    Option<Uuid>,
    bool,
    bool,
);

fn into_response(row: OrderRow) -> OrderResponse {
    let (
        id,
        reference,
        product,
        country,
        country_code,
        price_ngn,
        status,
        phone_number,
        code,
        expires_at,
        created_at,
        offer_id,
        activation_open,
        has_messages,
    ) = row;

    let cancellable = matches!(status.as_str(), "reserved" | "awaiting_code")
        && code.as_deref().map(str::trim).unwrap_or("").is_empty()
        && !has_messages;

    OrderResponse {
        id,
        reference,
        product,
        country,
        country_code,
        price_ngn: price_ngn.normalize().to_string(),
        status,
        phone_number,
        code,
        expires_at: expires_at.map(|t| t.to_rfc3339()),
        created_at: created_at.to_rfc3339(),
        offer_id,
        activation_open,
        cancellable,
        messages: Vec::new(),
    }
}

async fn load_order(state: &AppState, user_id: Uuid, id: Uuid) -> ApiResult<OrderResponse> {
    let row: Option<OrderRow> = sqlx::query_as(&format!(
        "SELECT {ORDER_COLUMNS} {ORDER_FROM} WHERE o.id = $1 AND o.user_id = $2"
    ))
    .bind(id)
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;

    let mut response = row.map(into_response).ok_or(ApiError::NotFound)?;

    let messages: Vec<(Option<String>, String, Option<String>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT sender, text, code, received_at
           FROM number_messages WHERE order_id = $1
          ORDER BY received_at, id",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await?;

    response.messages = messages
        .into_iter()
        .map(|(sender, text, code, received_at)| MessageResponse {
            sender,
            text,
            code,
            received_at: received_at.to_rfc3339(),
        })
        .collect();
    response.cancellable = matches!(response.status.as_str(), "reserved" | "awaiting_code")
        && response.code.as_deref().map(str::trim).unwrap_or("").is_empty()
        && response.messages.is_empty();

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Environment};
    use axum::extract::FromRequestParts;
    use axum::response::IntoResponse;
    use serde::Serialize;
    use crate::funding_provider::{AnyFundingProvider, StubFunding};
    use crate::google_keys::GoogleKeys;
    use crate::notify::{AnyNotifier, LogNotifier};
    use crate::number_provider::{
        AnyNumberProvider, CountingStubProvider, NumberProviders, ScriptedStubProvider,
    };
    use crate::payout_provider;
    use crate::pricing::Rates;
    use crate::signer::{AnyAddressProvider, LocalSigner};
    use crate::test_database::IsolatedDatabase;
    use naivolt_auth::session::SessionKeys;
    use rust_decimal_macros::dec;
    use std::sync::Arc;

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
            fivesim_currency: Some("USD".into()),
            smspool_api_key: None,
            smspool_currency: Some("USD".into()),
            smspool_base_url: "https://api.smspool.net".into(),
            activate_keys: Vec::new(),
            google_allowed_emails: Vec::new(),
            admin_emails: Vec::new(),
            web_app_url: "http://localhost".into(),
            numbers_margin: dec!(1.25),
            numbers_min_price_fraction: Decimal::new(6, 1),
            usd_ngn_mid: dec!(1600),
            spread_ngn_per_usd: dec!(20),
            cors_allowed_origins: vec!["http://localhost:5173".into()],
            trusted_proxy_loopback: false,
            rate_limits: crate::config::RateLimitQuotas::defaults(),
            operator_totp_key: None,
            admin_refund_cap_ngn: rust_decimal::Decimal::from(100_000),
        }
    }

    #[tokio::test]
    async fn concurrent_purchase_replay_calls_supplier_once() {
        let database = IsolatedDatabase::new("number_purchase_test").await;
        let pool = database.pool.clone();
        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email) VALUES ('purchase-race@example.test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let user_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, user_id, asset)
             VALUES ('user_ngn', $1, 'NGN') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let float_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, asset)
             VALUES ('naira_bank_float', 'NGN') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let funding_journal: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_journals (kind, reference, idempotency_key)
             VALUES ('ngn_funding', 'purchase-race-funding', 'purchase-race-funding') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut funding = pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO ledger_entries (journal_id, account_id, asset, amount)
             VALUES ($1, $2, 'NGN', -100000), ($1, $3, 'NGN', 100000)",
        )
        .bind(funding_journal)
        .bind(user_account)
        .bind(float_account)
        .execute(&mut *funding)
        .await
        .unwrap();
        funding.commit().await.unwrap();

        let provider = CountingStubProvider::default();
        let config = test_config();
        let state = AppState {
            db: pool.clone(),
            numbers_min_price_fraction: rust_decimal::Decimal::new(6, 1),
            keys: Arc::new(SessionKeys::from_secret(config.jwt_secret.as_bytes()).unwrap()),
            notifier: Arc::new(AnyNotifier::Log(LogNotifier)),
            addresses: Arc::new(AnyAddressProvider::Local(
                LocalSigner::from_mnemonic(
                    crate::signer::tests::TEST_MNEMONIC,
                )
                .unwrap(),
            )),
            rates: Rates::new(&config),
            payouts: Arc::new(payout_provider::AnyPayoutProvider::Stub(
                payout_provider::StubProvider,
            )),
            numbers: Arc::new(AnyNumberProvider::CountingStub(provider.clone()).into()),
            funding: Arc::new(AnyFundingProvider::Stub(StubFunding)),
            google_keys: Arc::new(GoogleKeys::new()),
            google_client_id: None,
            dev_otp_code: None,
            auto_approve_kyc: false,
            google_allowed_emails: Arc::new(Vec::new()),
            admin_emails: std::sync::Arc::new(Vec::new()),
            operations_alert_email: None,
            operator_totp_key: None,
            admin_refund_cap_ngn: rust_decimal::Decimal::from(100_000),
            totp_lockouts: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            web_app_url: "http://localhost".into(),
            legacy: None,
        };
        let (product_slug, country_code, price): (String, String, Decimal) = sqlx::query_as(
            "SELECT p.slug, c.code, pr.price_ngn FROM number_prices pr
             JOIN number_products p ON p.id = pr.product_id
             JOIN number_countries c ON c.id = pr.country_id
             WHERE pr.active AND p.active AND c.active ORDER BY p.id, c.id LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let key = Uuid::new_v4().to_string();
        let request = CreateOrderBody {
            offer_id: None,
            product_slug,
            country_code,
            expected_price_ngn: Some(price.normalize().to_string()),
        };
        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", key.parse().unwrap());
        let replay_headers = headers.clone();
        let replay_request = request.clone();
        let user = || CurrentUser {
            id: user_id,
            tier_at_issue: 0,
            session_family: Uuid::new_v4(),
        };
        let first = create_order(
            State(state.clone()),
            user(),
            headers.clone(),
            Json(request.clone()),
        );
        let second = create_order(State(state.clone()), user(), headers, Json(request.clone()));
        let (first, second) = tokio::join!(first, second);
        let first = first.unwrap().0;
        let second = second.unwrap().0;
        assert_eq!(first.id, second.id);
        assert_eq!(provider.buy_calls(), 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM number_orders WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM ledger_journals WHERE kind = 'number_reserve'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT idempotency_key FROM ledger_journals WHERE kind = 'number_reserve'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            format!("number-reserve:{user_id}:{key}")
        );

        sqlx::query("UPDATE number_prices SET active = false")
            .execute(&pool)
            .await
            .unwrap();
        let inactive_replay = create_order(
            State(state.clone()),
            user(),
            replay_headers,
            Json(replay_request),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(inactive_replay.id, first.id);
        assert_eq!(provider.buy_calls(), 1);

        sqlx::query("UPDATE number_prices SET active = true")
            .execute(&pool)
            .await
            .unwrap();
        let legacy_key = Uuid::new_v4();
        let legacy_reference = "NVNO-LEGACY-OVERLAP";
        let legacy_reservation: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_journals (kind, reference, idempotency_key)
             VALUES ('number_reserve', $1, $2) RETURNING id",
        )
        .bind(legacy_reference)
        .bind(legacy_key.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        let pending_account: Uuid = sqlx::query_scalar(
            "SELECT id FROM ledger_accounts
             WHERE kind = 'number_payable_pending' AND user_id IS NULL AND asset = 'NGN'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut legacy_tx = pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO ledger_entries (journal_id, account_id, asset, amount)
             VALUES ($1, $2, 'NGN', $4), ($1, $3, 'NGN', -$4)",
        )
        .bind(legacy_reservation)
        .bind(user_account)
        .bind(pending_account)
        .bind(price)
        .execute(&mut *legacy_tx)
        .await
        .unwrap();
        legacy_tx.commit().await.unwrap();
        let legacy_order: Uuid = sqlx::query_scalar(
            "INSERT INTO number_orders (
                 user_id, product_id, country_id, price_ngn, status, reference,
                 reserved_journal_id, idempotency_key, idempotency_payload_complete
             )
             SELECT $1, p.id, c.id, $2, 'reserved', $3, $4, $7, false
               FROM number_products p, number_countries c
              WHERE p.slug = $5 AND c.code = $6
             RETURNING id",
        )
        .bind(user_id)
        .bind(price)
        .bind(legacy_reference)
        .bind(legacy_reservation)
        .bind(&request.product_slug)
        .bind(&request.country_code)
        .bind(legacy_key)
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut legacy_headers = HeaderMap::new();
        legacy_headers.insert("Idempotency-Key", legacy_key.to_string().parse().unwrap());
        let legacy_replay = create_order(
            State(state.clone()),
            user(),
            legacy_headers,
            Json(request.clone()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(legacy_replay.id, legacy_order);
        assert_eq!(provider.buy_calls(), 1);

        sqlx::query(
            "UPDATE number_orders o
                SET idempotency_key = j.idempotency_key::UUID
               FROM ledger_journals j
              WHERE o.reserved_journal_id = j.id AND o.idempotency_key IS NULL",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("ALTER TABLE number_orders ALTER COLUMN idempotency_key SET NOT NULL")
            .execute(&pool)
            .await
            .unwrap();

        let closed_key = Uuid::new_v4();
        let mut closed_headers = HeaderMap::new();
        closed_headers.insert("Idempotency-Key", closed_key.to_string().parse().unwrap());
        let _ = create_order(State(state), user(), closed_headers, Json(request))
            .await
            .unwrap();
        assert_eq!(provider.buy_calls(), 2);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT idempotency_key
                   FROM ledger_journals
                  WHERE idempotency_key = $1",
            )
            .bind(format!("number-reserve:{user_id}:{closed_key}"))
            .fetch_one(&pool)
            .await
            .unwrap(),
            format!("number-reserve:{user_id}:{closed_key}")
        );

        database.cleanup().await;
    }

    fn test_state(pool: sqlx::PgPool, numbers: AnyNumberProvider) -> AppState {
        let config = test_config();
        AppState {
            db: pool,
            numbers_min_price_fraction: rust_decimal::Decimal::new(6, 1),
            keys: Arc::new(SessionKeys::from_secret(config.jwt_secret.as_bytes()).unwrap()),
            notifier: Arc::new(AnyNotifier::Log(LogNotifier)),
            addresses: Arc::new(AnyAddressProvider::Local(
                LocalSigner::from_mnemonic(
                    crate::signer::tests::TEST_MNEMONIC,
                )
                .unwrap(),
            )),
            rates: Rates::new(&config),
            payouts: Arc::new(payout_provider::AnyPayoutProvider::Stub(
                payout_provider::StubProvider,
            )),
            numbers: Arc::new(numbers.into()),
            funding: Arc::new(AnyFundingProvider::Stub(StubFunding)),
            google_keys: Arc::new(GoogleKeys::new()),
            google_client_id: None,
            dev_otp_code: None,
            auto_approve_kyc: false,
            google_allowed_emails: Arc::new(Vec::new()),
            admin_emails: std::sync::Arc::new(Vec::new()),
            operations_alert_email: None,
            operator_totp_key: None,
            admin_refund_cap_ngn: rust_decimal::Decimal::from(100_000),
            totp_lockouts: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            web_app_url: "http://localhost".into(),
            legacy: None,
        }
    }

    async fn awaiting_code_order(pool: &sqlx::PgPool, suffix: &str) -> (Uuid, Uuid) {
        use sqlx::Executor;
        let user_id: Uuid = sqlx::query_scalar("INSERT INTO users (email) VALUES ($1) RETURNING id")
            .bind(format!("cancel-{suffix}@example.test"))
            .fetch_one(pool)
            .await
            .unwrap();
        let user_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, user_id, asset)
             VALUES ('user_ngn', $1, 'NGN') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap();
        pool.execute(
            "INSERT INTO ledger_accounts (kind, asset) VALUES ('number_payable_pending', 'NGN')
             ON CONFLICT DO NOTHING;
             INSERT INTO ledger_accounts (kind, asset) VALUES ('number_revenue', 'NGN')
             ON CONFLICT DO NOTHING",
        )
        .await
        .unwrap();
        let pending: Uuid = sqlx::query_scalar(
            "SELECT id FROM ledger_accounts WHERE kind = 'number_payable_pending' AND asset = 'NGN'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let reference = format!("NVNO-CANCEL-{suffix}");
        let reserve_id: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_journals (kind, reference, idempotency_key)
             VALUES ('number_reserve', $1, $2) RETURNING id",
        )
        .bind(&reference)
        .bind(format!("reserve-cancel-{suffix}"))
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO ledger_entries (journal_id, account_id, asset, amount)
             VALUES ($1, $2, 'NGN', 500), ($1, $3, 'NGN', -500)",
        )
        .bind(reserve_id)
        .bind(user_account)
        .bind(pending)
        .execute(pool)
        .await
        .unwrap();
        let order_id: Uuid = sqlx::query_scalar(
            "INSERT INTO number_orders (
                user_id, product_id, country_id, price_ngn, status, reference,
                reserved_journal_id, idempotency_key, idempotency_payload_complete,
                provider_order_id, reconciliation_payload_complete
             )
             SELECT $1, p.id, c.id, 500, 'awaiting_code', $2, $3, $4, true, $5, true
               FROM number_products p, number_countries c
              ORDER BY p.id, c.id LIMIT 1
             RETURNING id",
        )
        .bind(user_id)
        .bind(reference)
        .bind(reserve_id)
        .bind(Uuid::new_v4())
        .bind(format!("provider-{suffix}"))
        .fetch_one(pool)
        .await
        .unwrap();
        (user_id, order_id)
    }

    #[tokio::test]
    async fn cancel_conflicts_when_the_supplier_already_has_sms() {
        let database = IsolatedDatabase::new("number_cancel_received_test").await;
        let (user_id, order_id) = awaiting_code_order(&database.pool, "RECV").await;
        let state = test_state(
            database.pool.clone(),
            AnyNumberProvider::ScriptedStub(ScriptedStubProvider::received()),
        );
        let err = match cancel_order(State(state), CurrentUser {
            id: user_id,
            tier_at_issue: 0,
            session_family: Uuid::new_v4(),
        }, Path(order_id))
        .await
        {
            Ok(_) => panic!("expected cancel to be blocked after SMS"),
            Err(error) => error,
        };
        assert!(matches!(err, ApiError::Conflict(_)));
        let journals: (String, i64, i64) = sqlx::query_as(
            "SELECT status,
                (CASE WHEN settled_journal_id IS NOT NULL THEN 1 ELSE 0 END)::BIGINT,
                (CASE WHEN refunded_journal_id IS NOT NULL THEN 1 ELSE 0 END)::BIGINT
               FROM number_orders WHERE id = $1",
        )
        .bind(order_id)
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(journals, ("delivered".into(), 1, 0));
        database.cleanup().await;
    }

    #[tokio::test]
    async fn cancel_refunds_when_the_supplier_is_still_pending() {
        let database = IsolatedDatabase::new("number_cancel_pending_test").await;
        let (user_id, order_id) = awaiting_code_order(&database.pool, "PEND").await;
        let state = test_state(
            database.pool.clone(),
            AnyNumberProvider::ScriptedStub(ScriptedStubProvider::pending()),
        );
        let response = cancel_order(State(state), CurrentUser {
            id: user_id,
            tier_at_issue: 0,
            session_family: Uuid::new_v4(),
        }, Path(order_id))
        .await
        .unwrap()
        .0;
        assert_eq!(response.status, "cancelled");
        let journals: (i64, i64) = sqlx::query_as(
            "SELECT
                (CASE WHEN settled_journal_id IS NOT NULL THEN 1 ELSE 0 END)::BIGINT,
                (CASE WHEN refunded_journal_id IS NOT NULL THEN 1 ELSE 0 END)::BIGINT
               FROM number_orders WHERE id = $1",
        )
        .bind(order_id)
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(journals, (0, 1));
        database.cleanup().await;
    }

    #[tokio::test]
    async fn cancel_does_not_refund_when_supplier_check_fails() {
        let database = IsolatedDatabase::new("number_cancel_check_fail_test").await;
        let (user_id, order_id) = awaiting_code_order(&database.pool, "FAIL").await;
        let state = test_state(
            database.pool.clone(),
            AnyNumberProvider::ScriptedStub(ScriptedStubProvider::failing()),
        );
        let err = match cancel_order(State(state), CurrentUser {
            id: user_id,
            tier_at_issue: 0,
            session_family: Uuid::new_v4(),
        }, Path(order_id))
        .await
        {
            Ok(_) => panic!("expected supplier check failure to keep the order open"),
            Err(error) => error,
        };
        assert!(matches!(err, ApiError::ServiceUnavailable(_)));
        let status: String = sqlx::query_scalar("SELECT status FROM number_orders WHERE id = $1")
            .bind(order_id)
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert_eq!(status, "awaiting_code");
        database.cleanup().await;
    }

    #[tokio::test]
    async fn cancel_conflicts_when_reconcile_claim_is_held() {
        let database = IsolatedDatabase::new("number_cancel_claim_held_test").await;
        let (user_id, order_id) = awaiting_code_order(&database.pool, "HELD").await;
        sqlx::query(
            "UPDATE number_orders SET reconcile_claim_token=$2, reconcile_claimed_until=now()+interval '60 seconds' WHERE id=$1",
        )
        .bind(order_id)
        .bind(Uuid::new_v4())
        .execute(&database.pool)
        .await
        .unwrap();
        let state = test_state(
            database.pool.clone(),
            AnyNumberProvider::ScriptedStub(ScriptedStubProvider::pending()),
        );
        let err = match cancel_order(
            State(state),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            Path(order_id),
        )
        .await
        {
            Ok(_) => panic!("expected cancel to wait on the live claim"),
            Err(error) => error,
        };
        assert!(matches!(err, ApiError::Conflict(_)));
        let status: String = sqlx::query_scalar("SELECT status FROM number_orders WHERE id = $1")
            .bind(order_id)
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert_eq!(status, "awaiting_code");
        database.cleanup().await;
    }

    /// "from NGN x" on the product grid must be a price the shop will actually
    /// sell. They read the same offers table, so a floor applied to one and not
    /// the other advertises a number nobody can buy.
    #[tokio::test]
    async fn the_advertised_from_price_is_one_the_shop_still_sells() {
        let database = IsolatedDatabase::new("from_price_matches").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        // stub_skus is whatsapp/NG at NGN 400 and NGN 160; the floor hides 160.
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "stub",
            &crate::number_offers::stub_skus(),
            true,
        )
        .await
        .unwrap();
        let state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );

        let summaries = products(
            State(state.clone()),
            Query(ProductQuery {
                q: Some("whatsapp".into()),
                limit: None,
            }),
        )
        .await
        .unwrap()
        .0;
        let whatsapp = summaries
            .iter()
            .find(|p| p.slug == "whatsapp")
            .expect("whatsapp is on the grid");

        let listed = list_offers(
            State(state),
            Query(OfferQuery {
                product: "whatsapp".into(),
                country: None,
            }),
        )
        .await
        .unwrap()
        .0;
        let cheapest_sellable = listed
            .iter()
            .map(|o| Decimal::from_str(&o.price_ngn).unwrap())
            .min()
            .expect("something is on sale");

        assert_eq!(
            whatsapp.from_price_ngn.as_deref(),
            Some(cheapest_sellable.normalize().to_string().as_str()),
            "the grid must quote a price the shop still sells"
        );
        assert_eq!(cheapest_sellable, dec!(400), "the hidden 160 tier must not be quoted");
        database.cleanup().await;
    }

    /// The pick badge and the low-success warning contradict each other, so
    /// the badge yields. Position alone used to decide it, which put the pick
    /// on a 4.76% Facebook number whenever that was all the floor left.
    #[tokio::test]
    async fn nothing_is_picked_when_the_best_row_is_one_we_warn_about() {
        let database = IsolatedDatabase::new("pick_not_on_warned").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        // Every option below the 40% warning line, as Facebook was in production.
        let skus = vec![crate::number_offers::OfferSku {
            provider: "stub",
            product_slug: "telegram".into(),
            country_code: "NG".into(),
            provider_product: "telegram-poor".into(),
            provider_country: "nigeria".into(),
            provider_operator: None,
            cost: dec!(2.00),
            currency: "USD".into(),
            success_rate: dec!(4.76),
            stock: 9,
        }];
        crate::number_offers::apply_provider_skus(&pool, &pricing, "stub", &skus, true)
            .await
            .unwrap();
        let listed = list_offers(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            Query(OfferQuery {
                product: "telegram".into(),
                country: Some("NG".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(listed.len(), 1);
        assert!(listed[0].low_success, "this row should carry the warning");
        assert!(
            !listed[0].recommended,
            "a row we warn about must never be the pick"
        );
        database.cleanup().await;
    }

    /// Facebook's stock is uniformly cheap, so the relative floor still lands
    /// on operators that take the money and never deliver. A per-app floor on
    /// supplier cost is what excludes them, and it must exclude them from the
    /// buy as well as the listing.
    #[tokio::test]
    async fn an_app_below_its_supplier_cost_floor_is_not_sold() {
        let database = IsolatedDatabase::new("product_cost_floor").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        // Two facebook SKUs either side of the $1.00 floor migration 0025 sets.
        let skus = vec![
            crate::number_offers::OfferSku {
                provider: "stub",
                product_slug: "facebook".into(),
                country_code: "NG".into(),
                provider_product: "facebook-dear".into(),
                provider_country: "nigeria".into(),
                provider_operator: None,
                cost: dec!(1.50),
                currency: "USD".into(),
                success_rate: dec!(70),
                stock: 10,
            },
            crate::number_offers::OfferSku {
                provider: "stub",
                product_slug: "facebook".into(),
                country_code: "NG".into(),
                provider_product: "facebook-cheap".into(),
                provider_country: "nigeria".into(),
                provider_operator: Some("budget".into()),
                cost: dec!(0.30),
                currency: "USD".into(),
                success_rate: dec!(95),
                stock: 400,
            },
        ];
        crate::number_offers::apply_provider_skus(&pool, &pricing, "stub", &skus, true)
            .await
            .unwrap();

        // Drop the relative floor so this proves the per-app cost floor alone.
        let mut listing_state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        listing_state.numbers_min_price_fraction = Decimal::ZERO;
        let listed = list_offers(
            State(listing_state),
            Query(OfferQuery {
                product: "facebook".into(),
                country: Some("NG".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(
            listed.len(),
            1,
            "the sub-dollar facebook source must not be listed even at 95%"
        );
        assert_eq!(listed[0].price_ngn, "3000");
        database.cleanup().await;
    }

    /// Cheap operators for an app and country are the ones that hand over a
    /// number and never deliver a code, so the cheap tier is neither listed
    /// nor buyable — hiding it is worth nothing if a stale page can still
    /// order it.
    #[tokio::test]
    async fn the_cheap_tier_is_hidden_and_cannot_be_bought() {
        let database = IsolatedDatabase::new("offer_price_floor").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        // stub_skus is whatsapp/NG twice: $0.20 -> NGN 400 and $0.08 -> NGN 160.
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "stub",
            &crate::number_offers::stub_skus(),
            true,
        )
        .await
        .unwrap();

        let listed = list_offers(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            Query(OfferQuery {
                product: "whatsapp".into(),
                country: Some("NG".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(listed.len(), 1, "only the dearest tier is listed");
        assert_eq!(listed[0].price_ngn, "400");

        // The hidden cheap offer must refuse the buy, not merely be unlisted.
        let cheap_id: Uuid = sqlx::query_scalar(
            "SELECT o.id FROM number_offers o
               JOIN number_products p ON p.id = o.product_id
              WHERE p.slug = 'whatsapp' AND o.price_ngn = 160",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email) VALUES ('floor@example.test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", Uuid::new_v4().to_string().parse().unwrap());
        let err = match create_order(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            headers,
            Json(CreateOrderBody {
                offer_id: Some(cheap_id),
                product_slug: String::new(),
                country_code: String::new(),
                expected_price_ngn: Some("160".into()),
            }),
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("a hidden cheap tier must not be buyable"),
        };
        assert!(matches!(err, ApiError::Conflict(_)), "{err:?}");
        let orders: i64 =
            sqlx::query_scalar("SELECT count(*) FROM number_orders WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(orders, 0, "a hidden tier must not create an order");
        database.cleanup().await;
    }

    #[tokio::test]
    async fn offers_list_ranks_and_warns_and_buy_pins_id() {
        let database = IsolatedDatabase::new("number_offers_api").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "stub",
            &crate::number_offers::stub_skus(),
            true,
        )
        .await
        .unwrap();
        // This case is about the low-success warning, which only exists for an
        // offer weak enough to warrant one — so it opts out of the price floor
        // that would otherwise hide that offer. The floor itself is covered by
        // the_cheap_tier_is_hidden_and_cannot_be_bought.
        let mut listing_state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        listing_state.numbers_min_price_fraction = Decimal::ZERO;
        let listed = list_offers(
            State(listing_state),
            Query(OfferQuery {
                product: "whatsapp".into(),
                country: Some("NG".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(listed.len(), 2);
        assert!(listed[0].recommended);
        assert!(!listed[0].low_success);
        assert!(listed[1].low_success);
        assert_eq!(
            listed[1].low_success_warning.as_deref(),
            Some(LOW_SUCCESS_WARNING)
        );
        let blob = serde_json::to_string(&listed).unwrap().to_ascii_lowercase();
        assert!(!blob.contains("smspool"));
        assert!(!blob.contains("5sim"));
        assert!(!blob.contains("fivesim"));
        assert!(!blob.contains("\"provider\""));

        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email) VALUES ('offers-buy@example.test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let user_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, user_id, asset)
             VALUES ('user_ngn', $1, 'NGN') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let float_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, asset)
             VALUES ('naira_bank_float', 'NGN') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let funding_journal: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_journals (kind, reference, idempotency_key)
             VALUES ('ngn_funding', 'offers-buy-funding', 'offers-buy-funding') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO ledger_entries (journal_id, account_id, asset, amount)
             VALUES ($1, $2, 'NGN', -100000), ($1, $3, 'NGN', 100000)",
        )
        .bind(funding_journal)
        .bind(user_account)
        .bind(float_account)
        .execute(&pool)
        .await
        .unwrap();

        let state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", Uuid::new_v4().to_string().parse().unwrap());
        let bought = create_order(
            State(state.clone()),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            headers,
            Json(CreateOrderBody {
                offer_id: Some(listed[0].id),
                product_slug: String::new(),
                country_code: String::new(),
                expected_price_ngn: Some(listed[0].price_ngn.clone()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(bought.offer_id, Some(listed[0].id));

        sqlx::query("UPDATE number_offers SET price_ngn = price_ngn + 50 WHERE id = $1")
            .bind(listed[1].id)
            .execute(&pool)
            .await
            .unwrap();
        let mut stale = HeaderMap::new();
        stale.insert("Idempotency-Key", Uuid::new_v4().to_string().parse().unwrap());
        let err = match create_order(
            State(state.clone()),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            stale,
            Json(CreateOrderBody {
                offer_id: Some(listed[1].id),
                product_slug: String::new(),
                country_code: String::new(),
                expected_price_ngn: Some(listed[1].price_ngn.clone()),
            }),
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("expected a price move"),
        };
        assert!(matches!(err, ApiError::PriceMoved { .. }));

        sqlx::query("UPDATE number_offers SET quantity = 0, active = false WHERE id = $1")
            .bind(listed[0].id)
            .execute(&pool)
            .await
            .unwrap();
        let listed_after = list_offers(
            State(state),
            Query(OfferQuery {
                product: "whatsapp".into(),
                country: Some("NG".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(listed_after.iter().all(|row| row.id != listed[0].id));
        database.cleanup().await;
    }

    #[tokio::test]
    async fn offers_rank_by_provider_rate_without_scaling_fractions() {
        let database = IsolatedDatabase::new("number_offers_provider_rate").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        let usa = crate::number_offers::OfferSku {
            provider: "fivesim",
            product_slug: "instagram".into(),
            country_code: "US".into(),
            provider_product: "instagram".into(),
            provider_country: "usa".into(),
            provider_operator: Some("virtual28".into()),
            cost: dec!(0.3),
            currency: "USD".into(),
            success_rate: dec!(72.32),
            stock: 25259,
        };
        let philippines_like = crate::number_offers::OfferSku {
            provider: "fivesim",
            product_slug: "instagram".into(),
            country_code: "NG".into(),
            provider_product: "instagram".into(),
            provider_country: "nigeria".into(),
            provider_operator: Some("virtual34".into()),
            cost: dec!(0.06),
            currency: "USD".into(),
            success_rate: dec!(0.93),
            stock: 235926,
        };
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "fivesim",
            &[usa, philippines_like],
            true,
        )
        .await
        .unwrap();
        let listed = list_offers(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            Query(OfferQuery {
                product: "instagram".into(),
                country: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].country_code, "US");
        assert_eq!(listed[0].success_rate, "72.32");
        assert!(listed[0].recommended);
        assert_eq!(listed[1].country_code, "NG");
        assert_eq!(listed[1].success_rate, "0.93");
        assert!(!listed[1].recommended);
        database.cleanup().await;
    }

    #[tokio::test]
    async fn offers_merge_same_success_and_skip_missing_rate() {
        let database = IsolatedDatabase::new("number_offers_merge").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        let high = crate::number_offers::stub_skus().into_iter().next().unwrap();
        let twin = crate::number_offers::OfferSku {
            provider: "fivesim",
            product_slug: high.product_slug.clone(),
            country_code: high.country_code.clone(),
            provider_product: "whatsapp".into(),
            provider_country: "nigeria".into(),
            provider_operator: Some("any".into()),
            cost: high.cost,
            currency: "USD".into(),
            success_rate: high.success_rate,
            stock: 3,
        };
        crate::number_offers::apply_provider_skus(&pool, &pricing, "stub", std::slice::from_ref(&high), true)
            .await
            .unwrap();
        crate::number_offers::apply_provider_skus(&pool, &pricing, "fivesim", std::slice::from_ref(&twin), false)
            .await
            .unwrap();
        let sources: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM number_offer_sources s
             JOIN number_offers o ON o.id = s.offer_id
             JOIN number_products p ON p.id = o.product_id
             WHERE p.slug = 'whatsapp' AND o.success_rate = 82",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(sources, 2);
        let offers: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM number_offers o
             JOIN number_products p ON p.id = o.product_id
             WHERE p.slug = 'whatsapp' AND o.success_rate = 82",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(offers, 1);
        database.cleanup().await;
    }

    #[test]
    fn assignment_cancel_uses_winning_offer_provider_not_initial() {
        // Failover: cheapest fivesim OOS, smspool wins. Cleanup must cancel smspool.
        assert_eq!(
            assignment_cancel_provider(Some("smspool"), "fivesim"),
            "smspool"
        );
        assert_eq!(
            assignment_cancel_provider(Some("fivesim"), "fivesim"),
            "fivesim"
        );
        // Legacy non-offer path has no winning override.
        assert_eq!(assignment_cancel_provider(None, "5sim"), "5sim");
        assert_eq!(assignment_cancel_provider(None, "stub"), "stub");
    }

    #[tokio::test]
    async fn offer_buy_blocked_when_funding_is_live_and_numbers_are_stub() {
        let database = IsolatedDatabase::new("offer_stub_live_funding").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "stub",
            &crate::number_offers::stub_skus(),
            true,
        )
        .await
        .unwrap();
        let offer_id: Uuid = sqlx::query_scalar(
            "SELECT o.id FROM number_offers o
             JOIN number_products p ON p.id = o.product_id
             WHERE p.slug = 'whatsapp' AND o.active
             ORDER BY o.success_rate DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let price: Decimal =
            sqlx::query_scalar("SELECT price_ngn FROM number_offers WHERE id = $1")
                .bind(offer_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email) VALUES ('offer-live-fund@example.test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let user_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, user_id, asset)
             VALUES ('user_ngn', $1, 'NGN') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let float_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, asset)
             VALUES ('naira_bank_float', 'NGN') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let funding_journal: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_journals (kind, reference, idempotency_key)
             VALUES ('ngn_funding', 'offer-live-fund', 'offer-live-fund') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO ledger_entries (journal_id, account_id, asset, amount)
             VALUES ($1, $2, 'NGN', -100000), ($1, $3, 'NGN', 100000)",
        )
        .bind(funding_journal)
        .bind(user_account)
        .bind(float_account)
        .execute(&pool)
        .await
        .unwrap();

        let mut state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        // Live Paystack with stub numbers: offer path must refuse before charging.
        state.funding = Arc::new(AnyFundingProvider::Paystack(
            crate::funding_provider::PaystackFunding::new("sk_test_not_used".into()),
        ));

        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", Uuid::new_v4().to_string().parse().unwrap());
        let err = match create_order(
            State(state),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            headers,
            Json(CreateOrderBody {
                offer_id: Some(offer_id),
                product_slug: String::new(),
                country_code: String::new(),
                expected_price_ngn: Some(price.normalize().to_string()),
            }),
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("stub offer must not buy when funding is live"),
        };
        assert!(matches!(err, ApiError::ServiceUnavailable(_)));
        let orders: i64 =
            sqlx::query_scalar("SELECT count(*) FROM number_orders WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(orders, 0);
        database.cleanup().await;
    }

    #[tokio::test]
    async fn catalogue_buy_blocked_when_funding_is_live_and_primary_is_stub() {
        let database = IsolatedDatabase::new("catalogue_stub_live_funding").await;
        let pool = database.pool.clone();
        let (product_slug, country_code, price) = IsolatedDatabase::first_listed_sku(&pool).await;
        let user_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "catalogue-live-fund@example.test",
            dec!(100000),
        )
        .await;

        let mut state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        state.funding = Arc::new(AnyFundingProvider::Paystack(
            crate::funding_provider::PaystackFunding::new("sk_test_not_used".into()),
        ));
        // SMSPool present makes NumberProviders::is_live true; catalogue still
        // buys from the stub primary and must refuse.
        state.numbers = Arc::new(NumberProviders {
            primary: AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            smspool: Some(crate::number_smspool::SmsPoolProvider::new(
                "key".into(),
                Some("USD".into()),
                None,
            )),
            activate: Vec::new(),
        });

        let err = match create_order(
            State(state),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            idempotency_headers(),
            Json(CreateOrderBody {
                offer_id: None,
                product_slug,
                country_code,
                expected_price_ngn: Some(price.normalize().to_string()),
            }),
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("catalogue stub must not buy when funding is live"),
        };
        assert!(matches!(err, ApiError::ServiceUnavailable(_)));
        let orders: i64 =
            sqlx::query_scalar("SELECT count(*) FROM number_orders WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(orders, 0);
        database.cleanup().await;
    }

    fn owner(id: Uuid) -> CurrentUser {
        CurrentUser {
            id,
            tier_at_issue: 0,
            session_family: Uuid::new_v4(),
        }
    }

    fn expect_err<T>(result: ApiResult<T>) -> ApiError {
        match result {
            Err(error) => error,
            Ok(_) => panic!("expected the handler to fail"),
        }
    }

    fn json_hides_suppliers<T: Serialize>(value: &T) {
        let blob = serde_json::to_string(value).unwrap().to_ascii_lowercase();
        assert!(!blob.contains("smspool"));
        assert!(!blob.contains("5sim"));
        assert!(!blob.contains("fivesim"));
        assert!(!blob.contains("\"provider\""));
    }

    fn wire_json<T: Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).unwrap()
    }

    async fn error_body(error: ApiError) -> serde_json::Value {
        let response = error.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn idempotency_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", Uuid::new_v4().to_string().parse().unwrap());
        headers
    }

    #[tokio::test]
    async fn catalog_products_and_countries_honour_stock_and_search_limits() {
        // covers: AC-1 AC-3 (0004) public catalogue, no supplier names, empty stock
        let database = IsolatedDatabase::new("number_catalog_limits").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        let mut skus = crate::number_offers::stub_skus();
        skus.push(crate::number_offers::OfferSku {
            provider: "stub",
            product_slug: "telegram".into(),
            country_code: "NG".into(),
            provider_product: "telegram".into(),
            provider_country: "nigeria".into(),
            provider_operator: None,
            cost: Decimal::new(15, 2),
            currency: "USD".into(),
            success_rate: Decimal::from(80),
            stock: 5,
        });
        crate::number_offers::apply_provider_skus(&pool, &pricing, "stub", &skus, true)
            .await
            .unwrap();
        let (slug, _country, _price) = IsolatedDatabase::first_listed_sku(&pool).await;
        sqlx::query("UPDATE number_prices SET stock = 8")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE number_prices SET stock = 0
              WHERE product_id = (SELECT id FROM number_products WHERE slug = $1)",
        )
        .bind(&slug)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE number_offer_sources SET stock = 0
              WHERE offer_id IN (
                    SELECT o.id FROM number_offers o
                     JOIN number_products p ON p.id = o.product_id
                    WHERE p.slug = $1
              )",
        )
        .bind(&slug)
        .execute(&pool)
        .await
        .unwrap();

        let state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        let featured = catalog(State(state.clone())).await.unwrap().0;
        json_hides_suppliers(&featured);
        let featured_json = wire_json(&featured);
        let matching = featured.iter().find(|product| product.slug == slug);
        if let Some(product) = matching {
            assert!(product.countries.iter().all(|country| !country.in_stock));
            assert!(product.countries.iter().all(|country| {
                country.price_ngn.parse::<rust_decimal::Decimal>().is_ok()
            }));
            let json_product = featured_json
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["slug"] == slug)
                .unwrap();
            assert_eq!(json_product["countries"][0]["inStock"], false);
            assert!(json_product["countries"][0]["priceNgn"].is_string());
        }

        let page = products(
            State(state.clone()),
            Query(ProductQuery {
                q: None,
                limit: Some(1),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(page.len(), 1);
        assert_ne!(page[0].slug, slug);
        json_hides_suppliers(&page);

        let search = products(
            State(state.clone()),
            Query(ProductQuery {
                q: Some("zzzz-no-such-product".into()),
                limit: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(search.is_empty());

        sqlx::query("UPDATE number_products SET sort_order = 900 WHERE slug = $1")
            .bind(&slug)
            .execute(&pool)
            .await
            .unwrap();
        let featured_after = catalog(State(state.clone())).await.unwrap().0;
        assert!(featured_after.iter().all(|product| product.slug != slug));

        let unknown = expect_err(
            list_offers(
                State(state.clone()),
                Query(OfferQuery {
                    product: "not-a-real-product".into(),
                    country: None,
                }),
            )
            .await,
        );
        assert!(matches!(unknown, ApiError::BadRequest(_)));

        let empty_country = list_offers(
            State(state.clone()),
            Query(OfferQuery {
                product: slug.clone(),
                country: Some("ZZ".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(empty_country.is_empty());
        json_hides_suppliers(&empty_country);

        let countries = product_countries(State(state), Path(slug.clone()))
            .await
            .unwrap()
            .0;
        assert!(countries.is_empty());
        database.cleanup().await;
    }

    #[tokio::test]
    async fn private_number_routes_reject_a_missing_bearer_token() {
        // covers: AC-4 private number routes require a bearer token
        use tower::ServiceExt;
        let database = IsolatedDatabase::new("number_auth_missing").await;
        let state = test_state(
            database.pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        let request = axum::http::Request::builder()
            .uri("/numbers/orders")
            .body(())
            .unwrap();
        let (mut parts, _) = request.into_parts();
        let rejected = match CurrentUser::from_request_parts(&mut parts, &state).await {
            Err(error) => error,
            Ok(_) => panic!("a missing bearer token must not authenticate"),
        };
        assert!(matches!(rejected, ApiError::Unauthorized));

        let bad = axum::http::Request::builder()
            .uri("/numbers/orders")
            .header(axum::http::header::AUTHORIZATION, "Bearer not-a-token")
            .body(())
            .unwrap();
        let (mut parts, _) = bad.into_parts();
        let rejected = match CurrentUser::from_request_parts(&mut parts, &state).await {
            Err(error) => error,
            Ok(_) => panic!("a forged bearer token must not authenticate"),
        };
        assert!(matches!(rejected, ApiError::Unauthorized));

        let app = routes().with_state(state);
        for uri in [
            "/numbers/orders",
            "/numbers/orders/00000000-0000-0000-0000-000000000001",
            "/numbers/orders/00000000-0000-0000-0000-000000000001/cancel",
        ] {
            let method = if uri.ends_with("/cancel") {
                axum::http::Method::POST
            } else {
                axum::http::Method::GET
            };
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "UNAUTHORIZED");
            json_hides_suppliers(&body);
        }
        database.cleanup().await;
    }

    #[tokio::test]
    async fn another_user_cannot_read_or_cancel_an_order() {
        // covers: AC-4 ownership, no inbox leak to another user
        let database = IsolatedDatabase::new("number_ownership").await;
        let pool = database.pool.clone();
        let owner_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "owner@example.test",
            dec!(100000),
        )
        .await;
        let stranger_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "stranger@example.test",
            dec!(100000),
        )
        .await;
        let (product_slug, country_code, price) = IsolatedDatabase::first_listed_sku(&pool).await;
        let created = create_order(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            owner(owner_id),
            idempotency_headers(),
            Json(CreateOrderBody {
                offer_id: None,
                product_slug,
                country_code,
                expected_price_ngn: Some(price.normalize().to_string()),
            }),
        )
        .await
        .unwrap()
        .0;

        let read = expect_err(
            get_order(
                State(test_state(
                    pool.clone(),
                    AnyNumberProvider::Stub(crate::number_provider::StubProvider),
                )),
                owner(stranger_id),
                Path(created.id),
            )
            .await,
        );
        assert!(matches!(read, ApiError::NotFound));

        let cancel = expect_err(
            cancel_order(
                State(test_state(
                    pool.clone(),
                    AnyNumberProvider::Stub(crate::number_provider::StubProvider),
                )),
                owner(stranger_id),
                Path(created.id),
            )
            .await,
        );
        assert!(matches!(cancel, ApiError::NotFound));
        database.cleanup().await;
    }

    #[tokio::test]
    async fn list_and_detail_include_lifecycle_fields_without_supplier_names() {
        // covers: AC-3 (0004) AC-7 AC-9 (0005) activationOpen, cancellable, camelCase
        let database = IsolatedDatabase::new("number_lifecycle_json").await;
        let pool = database.pool.clone();
        let user_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "lifecycle@example.test",
            dec!(100000),
        )
        .await;
        let (product_slug, country_code, price) = IsolatedDatabase::first_listed_sku(&pool).await;
        let created = create_order(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            owner(user_id),
            idempotency_headers(),
            Json(CreateOrderBody {
                offer_id: None,
                product_slug,
                country_code,
                expected_price_ngn: Some(price.normalize().to_string()),
            }),
        )
        .await
        .unwrap()
        .0;
        sqlx::query(
            "INSERT INTO number_messages (order_id, sender, text, received_at)
             VALUES ($1, 'A', 'first', NOW() - INTERVAL '2 minutes'),
                    ($1, 'B', 'second', NOW() - INTERVAL '1 minute')",
        )
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();

        let listed = list_orders(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            owner(user_id),
        )
        .await
        .unwrap()
        .0;
        json_hides_suppliers(&listed);
        let listed_json = wire_json(&listed);
        assert_eq!(listed[0].id, created.id);
        assert!(listed[0].activation_open);
        assert!(!listed[0].cancellable);
        assert!(listed[0].messages.is_empty());
        assert_eq!(listed[0].price_ngn, price.normalize().to_string());
        assert_eq!(listed_json[0]["activationOpen"], true);
        assert_eq!(listed_json[0]["cancellable"], false);
        assert_eq!(listed_json[0]["priceNgn"], price.normalize().to_string());
        assert!(listed_json[0].get("expiresAt").is_some());
        assert!(listed_json[0].get("messages").is_none());

        let detail = get_order(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            owner(user_id),
            Path(created.id),
        )
        .await
        .unwrap()
        .0;
        json_hides_suppliers(&detail);
        let detail_json = wire_json(&detail);
        assert!(detail.activation_open);
        assert!(!detail.cancellable);
        assert_eq!(detail.messages.len(), 2);
        assert_eq!(detail.messages[0].text, "first");
        assert_eq!(detail.messages[1].text, "second");
        assert_eq!(detail_json["activationOpen"], true);
        assert_eq!(detail_json["priceNgn"], price.normalize().to_string());
        assert_eq!(detail_json["messages"][0]["receivedAt"].as_str().is_some(), true);
        assert_eq!(detail_json["messages"][0]["text"], "first");
        assert_eq!(detail_json["messages"][1]["text"], "second");
        database.cleanup().await;
    }

    #[tokio::test]
    async fn create_order_rejects_a_stale_price_and_insufficient_balance() {
        // covers: AC-7 (0004) PriceMoved; insufficient balance leaves no order
        let database = IsolatedDatabase::new("number_price_balance").await;
        let pool = database.pool.clone();
        let (product_slug, country_code, price) = IsolatedDatabase::first_listed_sku(&pool).await;
        let broke_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "broke@example.test",
            dec!(1),
        )
        .await;
        let funded_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "priced@example.test",
            dec!(100000),
        )
        .await;

        let stale = expect_err(
            create_order(
                State(test_state(
                    pool.clone(),
                    AnyNumberProvider::Stub(crate::number_provider::StubProvider),
                )),
                owner(funded_id),
                idempotency_headers(),
                Json(CreateOrderBody {
                    offer_id: None,
                    product_slug: product_slug.clone(),
                    country_code: country_code.clone(),
                    expected_price_ngn: Some((price - dec!(1)).normalize().to_string()),
                }),
            )
            .await,
        );
        let stale_body = error_body(stale).await;
        assert_eq!(stale_body["code"], "PRICE_MOVED");
        assert_eq!(stale_body["meta"]["priceNgn"], price.normalize().to_string());
        json_hides_suppliers(&stale_body);

        let broke = expect_err(
            create_order(
                State(test_state(
                    pool.clone(),
                    AnyNumberProvider::Stub(crate::number_provider::StubProvider),
                )),
                owner(broke_id),
                idempotency_headers(),
                Json(CreateOrderBody {
                    offer_id: None,
                    product_slug,
                    country_code,
                    expected_price_ngn: Some(price.normalize().to_string()),
                }),
            )
            .await,
        );
        assert!(matches!(broke, ApiError::InsufficientBalance));
        let orders: i64 = sqlx::query_scalar("SELECT count(*) FROM number_orders")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(orders, 0);
        database.cleanup().await;
    }

    #[tokio::test]
    async fn funding_then_a_stub_buy_reserves_once() {
        // covers: funding credit then spend; one number_reserve, no settle yet
        let database = IsolatedDatabase::new("number_fund_spend").await;
        let pool = database.pool.clone();
        let user_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "fund-spend@example.test",
            dec!(100000),
        )
        .await;
        let (product_slug, country_code, price) = IsolatedDatabase::first_listed_sku(&pool).await;
        let created = create_order(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            owner(user_id),
            idempotency_headers(),
            Json(CreateOrderBody {
                offer_id: None,
                product_slug,
                country_code,
                expected_price_ngn: Some(price.normalize().to_string()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(created.status, "awaiting_code");
        assert!(created
            .phone_number
            .as_deref()
            .unwrap()
            .starts_with("+000"));
        json_hides_suppliers(&created);

        let (reserves, settlements, refunds): (i64, i64, i64) = sqlx::query_as(
            "SELECT
                COUNT(*) FILTER (WHERE kind = 'number_reserve'),
                COUNT(*) FILTER (WHERE kind = 'number_settle'),
                COUNT(*) FILTER (WHERE kind = 'number_refund')
               FROM ledger_journals
              WHERE reference = $1",
        )
        .bind(&created.reference)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(reserves, 1);
        assert_eq!(settlements, 0);
        assert_eq!(refunds, 0);

        let remaining: Decimal = sqlx::query_scalar(
            "SELECT COALESCE(SUM(e.amount), 0)
               FROM ledger_entries e
               JOIN ledger_accounts a ON a.id = e.account_id
              WHERE a.user_id = $1 AND a.kind = 'user_ngn'",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            AccountKind::UserNgn.user_facing_balance(remaining),
            dec!(100000) - price
        );
        database.cleanup().await;
    }

    #[tokio::test]
    async fn out_of_stock_buy_refunds_the_reservation() {
        // covers: refused buy refunds; user NGN restored
        let database = IsolatedDatabase::new("number_oos_refund").await;
        let pool = database.pool.clone();
        let user_id = IsolatedDatabase::insert_funded_user(
            &pool,
            "oos@example.test",
            dec!(100000),
        )
        .await;
        let (product_slug, country_code, price) = IsolatedDatabase::first_listed_sku(&pool).await;
        let err = expect_err(
            create_order(
                State(test_state(
                    pool.clone(),
                    AnyNumberProvider::ScriptedStub(ScriptedStubProvider::out_of_stock()),
                )),
                owner(user_id),
                idempotency_headers(),
                Json(CreateOrderBody {
                    offer_id: None,
                    product_slug,
                    country_code,
                    expected_price_ngn: Some(price.normalize().to_string()),
                }),
            )
            .await,
        );
        match &err {
            ApiError::ServiceUnavailable(message) => {
                assert!(message.contains("out of stock"));
            }
            other => panic!("expected out of stock, got {other:?}"),
        }
        json_hides_suppliers(&err.to_string());

        let (status, reason, reserves, refunds): (String, Option<String>, i64, i64) =
            sqlx::query_as(
                "SELECT o.status, o.failure_reason,
                        (SELECT count(*) FROM ledger_journals j
                          WHERE j.reference = o.reference AND j.kind = 'number_reserve'),
                        (SELECT count(*) FROM ledger_journals j
                          WHERE j.reference = o.reference AND j.kind = 'number_refund')
                   FROM number_orders o WHERE o.user_id = $1",
            )
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "failed");
        assert_eq!(reason.as_deref(), Some("supplier_rejected"));
        assert_eq!(reserves, 1);
        assert_eq!(refunds, 1);

        let remaining: Decimal = sqlx::query_scalar(
            "SELECT COALESCE(SUM(e.amount), 0)
               FROM ledger_entries e
               JOIN ledger_accounts a ON a.id = e.account_id
              WHERE a.user_id = $1 AND a.kind = 'user_ngn'",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            AccountKind::UserNgn.user_facing_balance(remaining),
            dec!(100000)
        );
        database.cleanup().await;
    }

    #[tokio::test]
    async fn sell_flags_filter_merged_offer_quantity_and_buy_source() {
        let database = IsolatedDatabase::new("sell_flags_offer").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        let fivesim = crate::number_offers::OfferSku {
            provider: "fivesim",
            product_slug: "whatsapp".into(),
            country_code: "NG".into(),
            provider_product: "whatsapp".into(),
            provider_country: "nigeria".into(),
            provider_operator: Some("any".into()),
            cost: Decimal::new(50, 2),
            currency: "USD".into(),
            success_rate: Decimal::from(82),
            stock: 3,
        };
        let smspool = crate::number_offers::OfferSku {
            provider: "smspool",
            product_slug: "whatsapp".into(),
            country_code: "NG".into(),
            provider_product: "wa".into(),
            provider_country: "NG".into(),
            provider_operator: None,
            cost: Decimal::new(1, 2),
            currency: "USD".into(),
            success_rate: Decimal::from(82),
            stock: 10,
        };
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "fivesim",
            std::slice::from_ref(&fivesim),
            true,
        )
        .await
        .unwrap();
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "smspool",
            std::slice::from_ref(&smspool),
            true,
        )
        .await
        .unwrap();

        let listed = list_offers(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            Query(OfferQuery {
                product: "whatsapp".into(),
                country: Some("NG".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].quantity, 3);
        let blob = serde_json::to_string(&listed).unwrap().to_ascii_lowercase();
        assert!(!blob.contains("smspool"));
        assert!(!blob.contains("5sim"));
        assert!(!blob.contains("fivesim"));

        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email) VALUES ('sell-flags@example.test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let user_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, user_id, asset)
             VALUES ('user_ngn', $1, 'NGN') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let float_account: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts (kind, asset)
             VALUES ('naira_bank_float', 'NGN') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let funding_journal: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_journals (kind, reference, idempotency_key)
             VALUES ('ngn_funding', 'sell-flags-funding', 'sell-flags-funding') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO ledger_entries (journal_id, account_id, asset, amount)
             VALUES ($1, $2, 'NGN', -100000), ($1, $3, 'NGN', 100000)",
        )
        .bind(funding_journal)
        .bind(user_account)
        .bind(float_account)
        .execute(&pool)
        .await
        .unwrap();

        let state = test_state(
            pool.clone(),
            AnyNumberProvider::Stub(crate::number_provider::StubProvider),
        );
        let mut headers = HeaderMap::new();
        headers.insert("Idempotency-Key", Uuid::new_v4().to_string().parse().unwrap());
        let bought = create_order(
            State(state),
            CurrentUser {
                id: user_id,
                tier_at_issue: 0,
                session_family: Uuid::new_v4(),
            },
            headers,
            Json(CreateOrderBody {
                offer_id: Some(listed[0].id),
                product_slug: "whatsapp".into(),
                country_code: "NG".into(),
                expected_price_ngn: Some(listed[0].price_ngn.clone()),
            }),
        )
        .await
        .unwrap()
        .0;
        let provider: String =
            sqlx::query_scalar("SELECT provider FROM number_orders WHERE id = $1")
                .bind(bought.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(provider, "fivesim");
        database.cleanup().await;
    }

    #[tokio::test]
    async fn products_omit_platforms_that_only_have_disabled_sources() {
        let database = IsolatedDatabase::new("sell_flags_products").await;
        let pool = database.pool.clone();
        let pricing = crate::number_catalog::Pricing {
            usd_ngn: dec!(1600),
            margin: dec!(1.25),
            supplier_currency: Some("USD".into()),
        };
        crate::number_offers::apply_provider_skus(
            &pool,
            &pricing,
            "smspool",
            &[crate::number_offers::OfferSku {
                provider: "smspool",
                product_slug: "instagram".into(),
                country_code: "NG".into(),
                provider_product: "ig".into(),
                provider_country: "NG".into(),
                provider_operator: None,
                cost: Decimal::new(12, 2),
                currency: "USD".into(),
                success_rate: Decimal::from(70),
                stock: 4,
            }],
            true,
        )
        .await
        .unwrap();
        let page = products(
            State(test_state(
                pool.clone(),
                AnyNumberProvider::Stub(crate::number_provider::StubProvider),
            )),
            Query(ProductQuery {
                q: Some("instagram".into()),
                limit: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(page.is_empty());
        database.cleanup().await;
    }
}
