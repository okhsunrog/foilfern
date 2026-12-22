//! Exact MPN resolution through two indexes of the JLC/LCSC catalog: the
//! tscircuit index, then the product search of EasyEDA, which knows more
//! parts and their manufacturers. The raw EasyEDA source is still
//! authoritative. No fuzzy result, stock or price selects a component.

use std::collections::BTreeSet;
use std::path::Path;

use reqwest::Url;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{
    CachePolicy, EasyEdaProvider, Error, PartSource, canonical_lcsc, publish, read_current,
};

const MAX_SEARCH_BYTES: usize = 4 * 1024 * 1024;
const SEARCH_LIMIT: usize = 100;
const MAX_CANDIDATES: usize = 12;

/// An exact part number, optionally of one manufacturer.
#[derive(Debug, Clone, Copy)]
pub struct MpnQuery<'a> {
    /// Manufacturer part number.
    pub mpn: &'a str,
    /// Needed when several manufacturers sell a part of this number.
    pub manufacturer: Option<&'a str>,
}

impl<'a> From<&'a str> for MpnQuery<'a> {
    fn from(mpn: &'a str) -> Self {
        Self {
            mpn,
            manufacturer: None,
        }
    }
}

/// Unique exact supplier selection, with original index snapshot retained.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedMpn {
    /// Requested exact manufacturer part number.
    pub mpn: String,
    /// Canonical supplier identity.
    pub lcsc: String,
    /// Search URL (index evidence, not the authoritative CAD source).
    pub source_url: String,
    /// SHA-256 of the original index response.
    pub sha256: String,
    /// Whether resolution made no HTTP request.
    pub from_cache: bool,
}

/// A supplier index hint, never a verified CAD or purchasing identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MpnCandidate {
    /// Index manufacturer part number, including the order suffix.
    pub mpn: String,
    /// Supplier article for an explicit lookup after review.
    pub lcsc: String,
    /// Package label from the index, if supplied.
    pub package: Option<String>,
    /// Manufacturer, if the index knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    /// Pieces in stock at the time of the search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stock: Option<u64>,
}

/// Reviewable index result. Only Exact may proceed to automatic CAD acquisition.
#[derive(Debug)]
pub enum MpnLookup {
    /// One exact article, still subject to the CAD identity check.
    Exact(ResolvedMpn),
    /// No exact match or several orderable articles. Hints are for manual review.
    Review {
        /// Same failure reported by resolve_mpn.
        error: Error,
        /// Up to 12 distinct article numbers, without free-form supplier descriptions.
        candidates: Vec<MpnCandidate>,
        /// More matching hints exist in this index response.
        more: bool,
    },
}

#[derive(Debug, Clone, Copy)]
enum Index {
    /// jlcsearch.tscircuit.com, without manufacturers.
    Community,
    /// pro.easyeda.com.
    Catalog,
}

impl Index {
    fn folder(self) -> &'static str {
        match self {
            Self::Community => "jlcsearch-mpn-v1",
            Self::Catalog => "easyeda-products-v1",
        }
    }

    /// The products of a response, with untrusted texts bounded.
    fn rows(self, value: &Value) -> Result<Vec<MpnCandidate>, Error> {
        let (list, mpn, manufacturer) = match self {
            // The `mfr` field means manufacturer part number, not maker.
            Self::Community => (&value["components"], "mfr", None),
            Self::Catalog => (&value["result"]["productList"], "mpn", Some("manufacturer")),
        };
        let list = list
            .as_array()
            .ok_or_else(|| Error::Invalid("Supplier index has no components list.".into()))?;
        if list.len() >= SEARCH_LIMIT {
            return Err(Error::Invalid(
                "Supplier index results may be truncated; pass an explicit LCSC ID.".into(),
            ));
        }
        let text = |value: &Value, limit: usize| {
            value
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control))
                .map(str::to_owned)
        };
        let mut ids = BTreeSet::new();
        let mut rows = Vec::new();
        for row in list {
            let Some(name) = text(&row[mpn], 200) else {
                continue;
            };
            let id = match self {
                Self::Community => row["lcsc"].as_u64().map(|id| format!("C{id}")),
                Self::Catalog => text(&row["number"], 20),
            };
            let Some(Ok(lcsc)) = id.as_deref().map(canonical_lcsc) else {
                continue;
            };
            if ids.insert(lcsc.clone()) {
                rows.push(MpnCandidate {
                    mpn: name,
                    lcsc,
                    package: text(&row["package"], 150),
                    manufacturer: manufacturer.and_then(|key| text(&row[key], 150)),
                    stock: manufacturer.and_then(|_| row["stock"].as_u64()),
                });
            }
        }
        Ok(rows)
    }
}

/// Whether two names mean one manufacturer: `ST` and `STMicroelectronics`.
fn same_manufacturer(a: &str, b: &str) -> bool {
    let plain = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let (a, b) = (plain(a), plain(b));
    !a.is_empty() && !b.is_empty() && (a.starts_with(&b) || b.starts_with(&a))
}

/// The article of an exact match, or the reviewable failure.
fn select(rows: Vec<MpnCandidate>, query: MpnQuery<'_>) -> Result<String, MpnLookup> {
    let exact: Vec<&MpnCandidate> = rows
        .iter()
        .filter(|row| row.mpn.eq_ignore_ascii_case(query.mpn))
        .collect();
    let chosen: Vec<&MpnCandidate> = exact
        .iter()
        .copied()
        .filter(|row| {
            query.manufacturer.is_none_or(|wanted| {
                row.manufacturer
                    .as_deref()
                    .is_some_and(|name| same_manufacturer(name, wanted))
            })
        })
        .collect();
    if let [row] = chosen.as_slice() {
        return Ok(row.lcsc.clone());
    }
    let (error, mut candidates) = if exact.is_empty() {
        (Error::NoMatch(query.mpn.into()), rows)
    } else {
        // With an unknown manufacturer all makers of the part are hints.
        let shown = if chosen.is_empty() { exact } else { chosen };
        let mut ids: Vec<String> = shown.iter().map(|row| row.lcsc.clone()).collect();
        ids.sort();
        (
            Error::Ambiguous {
                mpn: query.mpn.into(),
                candidates: ids,
            },
            shown.into_iter().cloned().collect(),
        )
    };
    let more = candidates.len() > MAX_CANDIDATES;
    candidates.truncate(MAX_CANDIDATES);
    Err(MpnLookup::Review {
        error,
        candidates,
        more,
    })
}

impl EasyEdaProvider {
    /// Overrides the supplier index roots for a mirror or local test server.
    pub fn with_search_base(mut self, base: &str) -> Result<Self, Error> {
        let base = Url::parse(base).map_err(|e| Error::Invalid(e.to_string()))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(Error::Invalid("Index endpoint must use HTTP(S).".into()));
        }
        self.search_base = base.clone();
        self.catalog_base = base;
        Ok(self)
    }

    /// Resolves only an exact MPN. Duplicate exact supplier IDs are ambiguous;
    /// fuzzy names and possibly truncated responses never pick the first item.
    pub async fn resolve_mpn(
        &self,
        query: impl Into<MpnQuery<'_>>,
        cache: &Path,
        policy: CachePolicy,
        cancel: CancellationToken,
    ) -> Result<ResolvedMpn, Error> {
        match self.lookup_mpn(query, cache, policy, cancel).await? {
            MpnLookup::Exact(found) => Ok(found),
            MpnLookup::Review { error, .. } => Err(error),
        }
    }

    /// Like resolve_mpn, retaining candidates from the same HTTP responses
    /// when no exact article can be selected. Negative searches never
    /// replace a verified cache entry.
    pub async fn lookup_mpn(
        &self,
        query: impl Into<MpnQuery<'_>>,
        cache: &Path,
        policy: CachePolicy,
        cancel: CancellationToken,
    ) -> Result<MpnLookup, Error> {
        let query = query.into();
        let query = MpnQuery {
            mpn: query.mpn.trim(),
            ..query
        };
        let mpn = query.mpn;
        if mpn.is_empty() || mpn.len() > 200 || mpn.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "MPN must contain 1–200 bytes without control characters.".into(),
            ));
        }
        let first = if query.manufacturer.is_none() {
            match self
                .search(Index::Community, query, cache, policy, cancel.clone())
                .await
            {
                Ok(MpnLookup::Exact(found)) => return Ok(MpnLookup::Exact(found)),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                other => Some(other),
            }
        } else {
            None
        };
        let second = self
            .search(Index::Catalog, query, cache, policy, cancel)
            .await;
        match (first, second) {
            (_, Ok(MpnLookup::Exact(found))) => Ok(MpnLookup::Exact(found)),
            (_, Err(Error::Cancelled)) => Err(Error::Cancelled),
            // Without anything from the catalog the first answer stands.
            (Some(first), Err(_)) => first,
            (Some(first @ Ok(_)), Ok(MpnLookup::Review { ref candidates, .. }))
                if candidates.is_empty() =>
            {
                first
            }
            (_, second) => second,
        }
    }

    async fn search(
        &self,
        index: Index,
        query: MpnQuery<'_>,
        cache: &Path,
        policy: CachePolicy,
        cancel: CancellationToken,
    ) -> Result<MpnLookup, Error> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mpn = query.mpn;
        let key = hex::encode(Sha256::digest(mpn.to_ascii_uppercase().as_bytes()));
        let directory = cache.join(index.folder()).join(key);
        let limit = SEARCH_LIMIT.to_string();
        let (base, path, gate) = match index {
            Index::Community => (&self.search_base, "api/search", &self.search_gate),
            Index::Catalog => (
                &self.catalog_base,
                "api/eda/product/search",
                &self.catalog_gate,
            ),
        };
        let mut url = base.join(path).map_err(|e| Error::Invalid(e.to_string()))?;
        match index {
            Index::Community => url
                .query_pairs_mut()
                .extend_pairs([("q", mpn), ("limit", &limit)]),
            Index::Catalog => url.query_pairs_mut().extend_pairs([
                ("keyword", mpn),
                ("currPage", "1"),
                ("pageSize", &limit),
            ]),
        };
        let cached = read_current(directory.clone(), "json", MAX_SEARCH_BYTES)
            .await?
            .filter(|_| !matches!(policy, CachePolicy::Refresh));
        let (hash, bytes, from_cache) = match cached {
            Some((hash, bytes)) => (hash, bytes, true),
            None if matches!(policy, CachePolicy::Offline) => {
                return Err(Error::Offline(mpn.into()));
            }
            None => {
                let bytes = gate
                    .fetch(
                        &self.manager,
                        url.clone(),
                        base.as_str(),
                        MAX_SEARCH_BYTES,
                        cancel.clone(),
                    )
                    .await?;
                (hex::encode(Sha256::digest(&bytes)), bytes, false)
            }
        };
        let rows = index.rows(&serde_json::from_slice(&bytes)?)?;
        let lcsc = match select(rows, query) {
            Ok(lcsc) => lcsc,
            Err(review) => return Ok(review),
        };
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if !from_cache {
            publish(directory, "json", hash.clone(), bytes).await?;
        }
        Ok(MpnLookup::Exact(ResolvedMpn {
            mpn: mpn.into(),
            lcsc,
            source_url: url.into(),
            sha256: hash,
            from_cache,
        }))
    }

    /// Acquires a unique exact MPN and independently verifies the returned CAD
    /// source's MPN. A stale/mistaken index cannot substitute a different part.
    pub async fn acquire_mpn(
        &self,
        query: impl Into<MpnQuery<'_>>,
        cache: &Path,
        policy: CachePolicy,
        cancel: CancellationToken,
    ) -> Result<PartSource, Error> {
        let resolved = self
            .resolve_mpn(query, cache, policy, cancel.clone())
            .await?;
        self.acquire_resolved(&resolved, cache, policy, cancel)
            .await
    }

    /// Fetch CAD for a previously resolved article and verify the MPN.
    pub async fn acquire_resolved(
        &self,
        resolved: &ResolvedMpn,
        cache: &Path,
        policy: CachePolicy,
        cancel: CancellationToken,
    ) -> Result<PartSource, Error> {
        let source = self.acquire(&resolved.lcsc, cache, policy, cancel).await?;
        if !source.mpn.eq_ignore_ascii_case(&resolved.mpn) {
            return Err(Error::Invalid(format!(
                "Supplier index resolved {:?} to {}, but CAD source reports {:?}.",
                resolved.mpn, resolved.lcsc, source.mpn
            )));
        }
        Ok(source)
    }
}

#[cfg(test)]
mod tests {
    use super::same_manufacturer;

    #[test]
    fn manufacturers_match_by_their_beginning() {
        for (a, b) in [
            ("ST", "STMicroelectronics"),
            ("DIODES", "Diodes Incorporated"),
            ("Tech Public", "TECH PUBLIC"),
        ] {
            assert!(same_manufacturer(a, b) && same_manufacturer(b, a));
        }
        for (a, b) in [("ST", "FirST"), ("ST", "TECH PUBLIC"), ("", "ST")] {
            assert!(!same_manufacturer(a, b));
        }
    }
}
