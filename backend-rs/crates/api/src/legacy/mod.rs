//! Users moving in from the legacy Supabase app (spec 0006).
//!
//! Supabase owns a user's naira until [`migrate::migrate`] locks it there; from
//! that instant our ledger does. Three rules carry the whole design:
//!
//! - **Never credit before the lock commits.** The credit reads the balance the
//!   lock read, under the same row lock, so there is one number and one owner.
//! - **Every credit is idempotent.** The opening journal is keyed by the legacy
//!   user, a late credit by the legacy transaction that caused it.
//! - **Supabase guards itself.** `deploy/interserver/legacy_guard.sql` refuses
//!   any spend on a moved account for every role, including the website's
//!   service role, so the lock does not depend on code we do not own.

pub mod alerts;
pub mod migrate;
pub mod source;
pub mod sync;
pub mod worker;

#[cfg(test)]
mod tests;

use anyhow::{bail, Context, Result};
use std::time::Duration;

/// Shown on the old website to a user whose account has moved. The guard
/// trigger keys on this exact text, so it is part of the contract.
pub const MOVED_REASON: &str = "Moved to the new Naivolt app";

pub struct Legacy {
    pub source: source::LegacySource,
    /// Off by default: the sync can run for days, and be checked against real
    /// data, before a single balance moves.
    pub enabled: bool,
    /// When set, only these emails (normalised) may move, even with moves on.
    /// For the first staff test: `LEGACY_MIGRATION_ONLY_EMAILS=a@x.com,b@x.com`.
    pub only_emails: Option<Vec<String>>,
    pub timings: Timings,
}

#[derive(Clone, Copy, Debug)]
pub struct Timings {
    pub poll: Duration,
    pub full_pass: Duration,
    pub sweep: Duration,
    /// How long sign-in waits for a move before answering "pending".
    pub sign_in_budget: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(30),
            full_pass: Duration::from_secs(60 * 60),
            sweep: Duration::from_secs(10 * 60),
            sign_in_budget: Duration::from_secs(3),
        }
    }
}

impl Legacy {
    /// Built from the environment. `None` when `LEGACY_DATABASE_URL` is unset,
    /// which is every deployment that has no legacy app to drain.
    pub async fn from_env() -> Result<Option<Self>> {
        let Some(url) = std::env::var("LEGACY_DATABASE_URL").ok().filter(|s| !s.trim().is_empty())
        else {
            return Ok(None);
        };
        let enabled = match std::env::var("LEGACY_MIGRATION_ENABLED").as_deref() {
            Ok("true") | Ok("1") => true,
            Ok("false") | Ok("0") | Ok("") | Err(_) => false,
            Ok(other) => bail!("LEGACY_MIGRATION_ENABLED must be true or false, got {other:?}"),
        };
        let only_emails = std::env::var("LEGACY_MIGRATION_ONLY_EMAILS")
            .ok()
            .map(|raw| raw.split(',').filter_map(normalise_email).collect::<Vec<_>>())
            .filter(|list| !list.is_empty());
        let mut timings = Timings::default();
        timings.poll = secs_env("LEGACY_POLL_SECONDS", timings.poll)?;
        timings.full_pass = minutes_env("LEGACY_FULL_RECONCILE_MINUTES", timings.full_pass)?;
        timings.sweep = minutes_env("LEGACY_SWEEP_MINUTES", timings.sweep)?;

        let source = source::LegacySource::connect(&url, "auth", "public")
            .await
            .context("connecting to the legacy Supabase database")?;
        Ok(Some(Self { source, enabled, only_emails, timings }))
    }
}

fn positive_env(key: &str) -> Result<Option<u64>> {
    match std::env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => {
            let n: u64 = raw.trim().parse().with_context(|| format!("{key} is not a number"))?;
            if n == 0 {
                bail!("{key} must be at least 1");
            }
            Ok(Some(n))
        }
        _ => Ok(None),
    }
}

fn secs_env(key: &str, fallback: Duration) -> Result<Duration> {
    Ok(positive_env(key)?.map(Duration::from_secs).unwrap_or(fallback))
}

fn minutes_env(key: &str, fallback: Duration) -> Result<Duration> {
    Ok(positive_env(key)?.map(|m| Duration::from_secs(m * 60)).unwrap_or(fallback))
}

/// Lowercased and trimmed: the exact normalisation of an email identity's
/// subject (`naivolt_auth::identifier`), so a synced account and a code sign-in
/// land on the same row.
pub fn normalise_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_ascii_lowercase();
    if email.is_empty() || !email.contains('@') {
        None
    } else {
        Some(email)
    }
}

/// Which way money moved, from the legacy transaction type. Amounts there are
/// all positive; the type carries the sign.
pub fn direction_of(kind: &str) -> Option<&'static str> {
    match kind {
        "deposit" | "refund" | "gift_card" | "crypto_swap" => Some("in"),
        "withdrawal" | "virtual_number" | "boost" => Some("out"),
        _ => None,
    }
}
