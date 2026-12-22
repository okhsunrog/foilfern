//! Exact part source acquisition with a local provider, no live dependency.

use foilfern_network::part_source::{CachePolicy, EasyEdaProvider, Error, canonical_lcsc};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn response(mpn: &str, lcsc: &str) -> serde_json::Value {
    json!({"success":true,"result":{
        "dataStr":{"head":{"c_para":{"Manufacturer Part":mpn,"Manufacturer":"Test maker","Supplier Part":lcsc}},"shape":[]},
        "packageDetail":{"dataStr":{"head":{"license":"preserve source attribution"},"shape":[]}}
    }})
}

async fn mount(server: &MockServer, data: serde_json::Value) {
    Mock::given(path("/api/products/C8734/components"))
        .respond_with(ResponseTemplate::new(200).set_body_json(data))
        .mount(server)
        .await;
}

#[tokio::test]
async fn exact_mpn_resolution_rejects_fuzzy_ambiguous_truncated_and_stale_index_results() {
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri())
        .unwrap()
        .with_search_base(&server.uri())
        .unwrap();
    let resolve = |policy| {
        provider.resolve_mpn(
            "TEST-PART-1",
            cache.path(),
            policy,
            CancellationToken::new(),
        )
    };
    let index = |components: serde_json::Value| {
        Mock::given(path("/api/search")).respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"components":components})),
        )
    };
    index(json!([{"lcsc":8734,"mfr":"TEST-PART-1TR"}]))
        .mount(&server)
        .await;
    assert!(matches!(
        resolve(CachePolicy::Refresh).await,
        Err(Error::NoMatch(_))
    ));
    server.reset().await;
    index(json!([{"lcsc":8734,"mfr":"TEST-PART-1"},{"lcsc":123,"mfr":"test-part-1"}]))
        .mount(&server)
        .await;
    match resolve(CachePolicy::Refresh).await.unwrap_err() {
        Error::Ambiguous { candidates, .. } => assert_eq!(candidates, vec!["C123", "C8734"]),
        error => panic!("{error}"),
    }
    server.reset().await;
    index(json!(vec![json!({"lcsc":8734,"mfr":"TEST-PART-1"}); 100]))
        .mount(&server)
        .await;
    assert!(matches!(
        resolve(CachePolicy::Refresh).await,
        Err(Error::Invalid(_))
    ));
    server.reset().await;
    index(json!([{"lcsc":8734,"mfr":"TEST-PART-1"},{"lcsc":8734,"mfr":"TEST-PART-1"},{"lcsc":9,"mfr":"TEST-PART-1TR"}])).mount(&server).await;
    assert_eq!(
        resolve(CachePolicy::PreferCache).await.unwrap().lcsc,
        "C8734"
    );
    mount(&server, response("WRONG-PART", "C8734")).await;
    assert!(matches!(
        provider
            .acquire_mpn(
                "TEST-PART-1",
                cache.path(),
                CachePolicy::PreferCache,
                CancellationToken::new()
            )
            .await,
        Err(Error::Invalid(_))
    ));
    server.reset().await;
    assert!(resolve(CachePolicy::Offline).await.unwrap().from_cache);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[test]
fn identities_cannot_be_used_as_paths_or_urls() {
    assert_eq!(canonical_lcsc(" c008734 ").unwrap(), "C8734");
    for value in [
        "C0",
        "8734",
        "C../../bad",
        "C1?q=x",
        "C",
        "C1/2",
        "C-1",
        "C999999999999999999999999999",
    ] {
        assert!(canonical_lcsc(value).is_err(), "{value}");
    }
}

#[tokio::test]
async fn source_cache_replays_offline_and_keeps_changed_snapshots() {
    let server = MockServer::start().await;
    mount(&server, response("TEST-PART-1", "C8734")).await;
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri()).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let source = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::PreferCache,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(source.mpn, "TEST-PART-1");
    assert!(!source.from_cache);
    assert!(source.snapshot.is_file());
    assert_eq!(
        source.raw["packageDetail"]["dataStr"]["head"]["license"],
        "preserve source attribution"
    );
    let offline = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::Offline,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(offline.from_cache);
    assert_eq!(source.sha256, offline.sha256);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.reset().await;
    mount(&server, response("TEST-PART-2", "C8734")).await;
    let refreshed = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::Refresh,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        refreshed.changed_from.as_deref(),
        Some(source.sha256.as_str())
    );
    assert!(source.snapshot.is_file());
    assert!(refreshed.snapshot.is_file());
    assert_ne!(source.snapshot, refreshed.snapshot);
    std::fs::write(&refreshed.snapshot, b"tampered").unwrap();
    let error = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::Offline,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Invalid(_)));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires the live EasyEDA product endpoint"]
async fn acquire_c8734_online() {
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::new(super::nam()).unwrap();
    let source = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::Refresh,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(source.mpn, "STM32F103C8T6");
    assert!(source.raw["dataStr"]["shape"].as_array().unwrap().len() >= 48);
    assert!(source.snapshot.is_file());
    eprintln!("C8734 source SHA-256: {}", source.sha256);
}

#[tokio::test]
async fn invalid_sources_missing_cache_and_cancellation_do_not_publish_snapshots() {
    let server = MockServer::start().await;
    mount(&server, response("WRONG-PART", "C123")).await;
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri()).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let error = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::Offline,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Offline(_)));
    assert!(server.received_requests().await.unwrap().is_empty());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        provider
            .acquire("C8734", cache.path(), CachePolicy::Refresh, cancel)
            .await,
        Err(Error::Cancelled)
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(matches!(
        provider
            .acquire(
                "C8734",
                cache.path(),
                CachePolicy::Refresh,
                CancellationToken::new()
            )
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(!cache.path().join("easyeda-v1/C8734/current").exists());
}

#[tokio::test]
async fn step_assets_are_verified_cached_and_never_replaced_by_error_pages() {
    let server = MockServer::start().await;
    let id = "a4b96ad857dc48c08dab3d0efdf20aec";
    let endpoint = format!("/qAxj6KHrDKw4blvCG8QJPs7Y/{id}");
    Mock::given(path(endpoint.clone()))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("ISO-10303-21;\nHEADER;ENDSEC;DATA;ENDSEC;END-ISO-10303-21;"),
        )
        .mount(&server)
        .await;
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri())
        .unwrap()
        .with_model_base(&server.uri())
        .unwrap();
    let cache = tempfile::tempdir().unwrap();
    let asset = provider
        .step_asset(
            id,
            cache.path(),
            CachePolicy::PreferCache,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(asset.file.is_file());
    let offline = provider
        .step_asset(
            id,
            cache.path(),
            CachePolicy::Offline,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(offline.from_cache);
    assert_eq!(offline.sha256, asset.sha256);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.reset().await;
    Mock::given(path(endpoint))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>error</html>"))
        .mount(&server)
        .await;
    assert!(
        provider
            .step_asset(
                id,
                cache.path(),
                CachePolicy::Refresh,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    let offline = provider
        .step_asset(
            id,
            cache.path(),
            CachePolicy::Offline,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(offline.sha256, asset.sha256);
    for id in ["../bad", "http://wrong", "not-a-uuid"] {
        assert!(
            provider
                .step_asset(
                    id,
                    cache.path(),
                    CachePolicy::Refresh,
                    CancellationToken::new()
                )
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn unresolved_mpn_exposes_bounded_hints_without_selecting_or_caching_them() {
    use foilfern_network::part_source::MpnLookup;
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri())
        .unwrap()
        .with_search_base(&server.uri())
        .unwrap();
    let lookup = || {
        provider.lookup_mpn(
            "TEST",
            cache.path(),
            CachePolicy::PreferCache,
            CancellationToken::new(),
        )
    };
    let mount = |components: serde_json::Value| {
        Mock::given(path("/api/search")).respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"components":components})),
        )
    };
    let rows: Vec<_>=(1..=15).map(|id|json!({"mfr":format!("TEST-{id}"),"lcsc":id,"package":"SOIC-8","description":"untrusted text"})).collect();
    mount(json!(rows)).mount(&server).await;
    let MpnLookup::Review {
        error,
        candidates,
        more,
    } = lookup().await.unwrap()
    else {
        panic!("fuzzy selection")
    };
    assert!(matches!(error, Error::NoMatch(_)));
    assert!(more);
    assert_eq!(candidates.len(), 12);
    assert_eq!(
        serde_json::to_value(&candidates[0]).unwrap(),
        json!({"mpn":"TEST-1","lcsc":"C1","package":"SOIC-8"})
    );
    server.reset().await;
    mount(json!([{"mfr":"TEST","lcsc":45},{"mfr":"test","lcsc":45},{"mfr":"TEST","lcsc":678},{"mfr":"TEST-X","lcsc":123}])).mount(&server).await;
    let MpnLookup::Review {
        error,
        candidates,
        more,
    } = lookup().await.unwrap()
    else {
        panic!("ambiguous selection")
    };
    assert!(matches!(error, Error::Ambiguous { .. }));
    assert!(!more);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[1].lcsc, "C678");
    assert!(matches!(
        provider
            .resolve_mpn(
                "TEST",
                cache.path(),
                CachePolicy::Offline,
                CancellationToken::new()
            )
            .await,
        Err(Error::Offline(_))
    ));
}

#[tokio::test]
async fn the_catalog_finds_parts_the_first_index_lacks_and_tells_makers_apart() {
    use foilfern_network::part_source::{MpnLookup, MpnQuery};
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri())
        .unwrap()
        .with_search_base(&server.uri())
        .unwrap();
    let lookup = |manufacturer: Option<&'static str>, policy| {
        provider.lookup_mpn(
            MpnQuery {
                mpn: "USBLC6-2SC6",
                manufacturer,
            },
            cache.path(),
            policy,
            CancellationToken::new(),
        )
    };
    Mock::given(path("/api/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"components":[]})))
        .mount(&server)
        .await;
    let product = |number: &str, mpn: &str, maker: &str| json!({"number":number,"mpn":mpn,"manufacturer":maker,"package":"SOT-23-6","stock":7});
    Mock::given(path("/api/eda/product/search"))
        .and(wiremock::matchers::query_param("keyword", "USBLC6-2SC6"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"result":{"productList":[
            product("C2827654", "USBLC6-2SC6", "TECH PUBLIC"),
            product("C7519", "USBLC6-2SC6", "ST"),
            product("C2969755", "USBLC6-2SC6Y", "ST")]}})),
        )
        .mount(&server)
        .await;
    let MpnLookup::Review {
        error, candidates, ..
    } = lookup(None, CachePolicy::PreferCache).await.unwrap()
    else {
        panic!("two makers sell this part")
    };
    assert!(
        error.to_string().contains("pass its manufacturer"),
        "{error}"
    );
    assert_eq!(
        serde_json::to_value(&candidates[1]).unwrap(),
        json!({"mpn":"USBLC6-2SC6","lcsc":"C7519","package":"SOT-23-6","manufacturer":"ST","stock":7})
    );
    let MpnLookup::Review { candidates, .. } = lookup(Some("Nexperia"), CachePolicy::PreferCache)
        .await
        .unwrap()
    else {
        panic!("another maker")
    };
    assert_eq!(candidates.len(), 2);
    let MpnLookup::Exact(found) = lookup(Some("STMicroelectronics"), CachePolicy::PreferCache)
        .await
        .unwrap()
    else {
        panic!("one part of this maker")
    };
    assert_eq!(found.lcsc, "C7519");
    server.reset().await;
    let MpnLookup::Exact(cached) = lookup(Some("ST"), CachePolicy::Offline).await.unwrap() else {
        panic!("cached")
    };
    assert!(cached.from_cache && cached.lcsc == "C7519");
}

#[tokio::test]
async fn supplier_throttling_blocks_queued_requests_without_blocking_cache() {
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri()).unwrap();
    mount(&server, response("TEST", "C8734")).await;
    provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::PreferCache,
            Default::default(),
        )
        .await
        .unwrap();
    server.reset().await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "120"))
        .expect(1)
        .mount(&server)
        .await;
    let other = provider.clone();
    let (a, b) = tokio::join!(
        provider.acquire(
            "C8735",
            cache.path(),
            CachePolicy::PreferCache,
            Default::default()
        ),
        other.acquire(
            "C8736",
            cache.path(),
            CachePolicy::PreferCache,
            Default::default()
        )
    );
    for err in [a.unwrap_err(), b.unwrap_err()] {
        assert!(matches!(
            err,
            Error::RateLimited {
                status: 429,
                retry_after_seconds: 1..=120
            }
        ));
    }
    assert!(
        other
            .acquire(
                "C8734",
                cache.path(),
                CachePolicy::PreferCache,
                Default::default()
            )
            .await
            .unwrap()
            .from_cache
    );
    assert!(matches!(
        other
            .acquire(
                "C8736",
                cache.path(),
                CachePolicy::Offline,
                Default::default()
            )
            .await,
        Err(Error::Offline(_))
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn rate_limit_retries_once_but_plain_forbidden_is_not_replayed() {
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri()).unwrap();
    Mock::given(path("/api/products/C8734/components"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    mount(&server, response("RETRY", "C8734")).await;
    let acquired = provider
        .acquire(
            "C8734",
            cache.path(),
            CachePolicy::PreferCache,
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(acquired.mpn, "RETRY");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    server.reset().await;
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .expect(2)
        .mount(&server)
        .await;
    assert!(
        matches!(provider.acquire("C8735",cache.path(),CachePolicy::Refresh,Default::default()).await,
        Err(Error::Http(e)) if e.status()==Some(reqwest::StatusCode::FORBIDDEN))
    );
    for id in ["C8736", "C8737"] {
        assert!(matches!(
            provider
                .acquire(id, cache.path(), CachePolicy::Refresh, Default::default())
                .await,
            Err(Error::Denied { .. })
        ));
    }
}

#[tokio::test]
async fn cancelled_wait_preserves_the_provider_pause() {
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let provider = EasyEdaProvider::with_base(super::nam(), &server.uri()).unwrap();
    Mock::given(wiremock::matchers::method("GET"))
        .respond_with(ResponseTemplate::new(403).insert_header("Retry-After", "2"))
        .expect(1)
        .mount(&server)
        .await;
    let cancel = CancellationToken::new();
    let delayed = provider.acquire("C8734", cache.path(), CachePolicy::Refresh, cancel.clone());
    let interruption = async {
        while server.received_requests().await.unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let (res, ()) = tokio::join!(delayed, interruption);
    assert!(matches!(res, Err(Error::Cancelled)));
    let second = provider
        .acquire(
            "C8735",
            cache.path(),
            CachePolicy::Refresh,
            Default::default(),
        )
        .await;
    assert!(matches!(
        second,
        Err(Error::RateLimited { status: 403, .. })
    ));
}
