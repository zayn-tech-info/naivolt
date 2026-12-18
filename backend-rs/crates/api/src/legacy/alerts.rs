//! Operator alerts for the migration.
//!
//! Stored first, emailed second: an alert that failed to send is still on the
//! admin page, and the dedupe key means a condition seen on every sync pass is
//! one alert, not one per pass.

use crate::notify::Notifier;
use crate::state::AppState;
use anyhow::Result;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Critical,
}

impl Severity {
    fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Critical => "critical",
        }
    }
}

/// Records an alert once per `dedupe_key`. Returns whether it was new.
pub async fn raise(
    state: &AppState,
    dedupe_key: &str,
    severity: Severity,
    kind: &str,
    legacy_user_id: Option<Uuid>,
    detail: Value,
) -> Result<bool> {
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO legacy_alerts (dedupe_key, severity, kind, legacy_user_id, detail)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (dedupe_key) DO NOTHING
         RETURNING id",
    )
    .bind(dedupe_key)
    .bind(severity.as_str())
    .bind(kind)
    .bind(legacy_user_id)
    .bind(&detail)
    .fetch_optional(&state.db)
    .await?;

    let Some(id) = inserted else { return Ok(false) };

    match severity {
        Severity::Critical => tracing::error!(%dedupe_key, %kind, ?legacy_user_id, %detail, "legacy migration alert"),
        Severity::Info => tracing::warn!(%dedupe_key, %kind, ?legacy_user_id, %detail, "legacy migration alert"),
    }

    if let Some(to) = &state.operations_alert_email {
        let category = format!("legacy {}: {kind}", severity.as_str());
        match state
            .notifier
            .send_operator_alert(to, dedupe_key, &category, chrono::Utc::now())
            .await
        {
            Ok(()) => {
                sqlx::query("UPDATE legacy_alerts SET notified_at = now() WHERE id = $1")
                    .bind(id)
                    .execute(&state.db)
                    .await?;
            }
            Err(err) => tracing::warn!(error = ?err, %dedupe_key, "legacy alert email failed; it stays on the admin page"),
        }
    }
    Ok(true)
}
