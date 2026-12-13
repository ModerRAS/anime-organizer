//! RSS Item 处理逻辑模块
//!
//! 协调整个处理流程：区分 magnet/torrent 类型，调用对应模块完成下载和提交。

use std::sync::Arc;
use tracing::{info, warn};

use crate::error::{AppError, Result};
use crate::rss::client::CloudDriveClientTrait;
use crate::rss::db::{compute_item_hash, RssDatabase};
use crate::rss::filter::{matches_filter, RssFilter};
use crate::rss::http_client::HttpClientTrait;
use crate::rss::parser::{parse_rss, RssItem};
use crate::rss::proxy::{build_http_client, ProxyConfig};
use crate::rss::torrent::download_torrent_to_magnet;

pub struct RssProcessor {
    http_client: Arc<dyn HttpClientTrait>,
    cd_client: Arc<dyn CloudDriveClientTrait>,
}

impl RssProcessor {
    pub fn new(
        http_client: Arc<dyn HttpClientTrait>,
        cd_client: Arc<dyn CloudDriveClientTrait>,
    ) -> Self {
        Self {
            http_client,
            cd_client,
        }
    }

    pub async fn process_subscription(
        &self,
        db: &RssDatabase,
        subscription_id: i64,
        rss_url: &str,
        filter: &Option<RssFilter>,
        target_folder: &str,
        verbose: bool,
    ) -> Result<usize> {
        let xml = self.http_client.get(rss_url).await?;

        let items = parse_rss(&xml)?;
        if verbose {
            info!("从 {} 获取到 {} 个 RSS 项", rss_url, items.len());
        }

        let mut submitted = 0;
        let mut deduplicated = 0;
        let mut failed = 0;
        let mut first_error = None;

        for item in &items {
            if !matches_filter(&item.title, filter) {
                if verbose {
                    info!("跳过（不匹配过滤器）: {}", item.title);
                }
                continue;
            }

            let item_hash = compute_item_hash(item.guid.as_deref(), &item.title);
            if db.is_item_processed(subscription_id, &item_hash)? {
                self.backfill_download_correlation(db, subscription_id, &item_hash, item, verbose)
                    .await?;
                if verbose {
                    info!("跳过（已处理）: {}", item.title);
                }
                continue;
            }

            match self
                .resolve_and_submit(db, subscription_id, item, target_folder, verbose)
                .await
            {
                Ok(SubmitOutcome::Submitted(info_hash)) => {
                    db.record_submitted_item(
                        subscription_id,
                        &item_hash,
                        &item.title,
                        info_hash.as_deref(),
                    )?;
                    submitted += 1;
                    info!("已提交: {}", item.title);
                }
                Ok(SubmitOutcome::Deduplicated { info_hash, owner }) => {
                    // Another subscription already created the CloudDrive
                    // offline task for this BTIH. Record only the processed
                    // item so this subscription never resubmits the stream,
                    // and never add a download task: the original owner keeps
                    // tracking (and organizing) that remote download.
                    db.mark_item_processed(subscription_id, &item_hash, &item.title)?;
                    deduplicated += 1;
                    info!(
                        "跳过（BTIH {info_hash} 已由订阅 {owner} 提交）: {}",
                        item.title
                    );
                }
                Err(e) => {
                    warn!("处理失败 '{}': {e}", item.title);
                    failed += 1;
                    first_error.get_or_insert_with(|| format!("'{}': {e}", item.title));
                }
            }
        }

        if verbose && deduplicated > 0 {
            info!("{} 个条目因 BTIH 已在其他订阅提交而跳过", deduplicated);
        }

        if let Some(error) = first_error {
            return Err(AppError::MetadataFetchError(format!(
                "{failed} 个 RSS 条目处理失败；首个错误: {error}"
            )));
        }

        Ok(submitted)
    }

    async fn backfill_download_correlation(
        &self,
        db: &RssDatabase,
        subscription_id: i64,
        item_hash: &str,
        item: &RssItem,
        verbose: bool,
    ) -> Result<()> {
        if !db.download_task_needs_correlation(subscription_id, item_hash)? {
            return Ok(());
        }
        let magnet = match self.resolve_magnet(item, verbose).await {
            Ok(magnet) => magnet,
            Err(error) => {
                warn!("回填下载关联失败 '{}': {error}", item.title);
                return Ok(());
            }
        };
        let Some(info_hash) = normalize_magnet_info_hash(&magnet) else {
            warn!("回填下载关联失败 '{}': 无有效的 v1 BTIH", item.title);
            return Ok(());
        };
        db.save_download_correlation(subscription_id, item_hash, &info_hash, None)?;
        info!("已回填下载关联: {}", item.title);
        Ok(())
    }

    async fn resolve_magnet(&self, item: &RssItem, verbose: bool) -> Result<String> {
        if let Some(ref magnet) = item.magnet {
            return Ok(magnet.clone());
        }
        if let Some(ref torrent_url) = item.torrent_url {
            if verbose {
                info!("下载 .torrent: {}", torrent_url);
            }
            let proxy_config = ProxyConfig::from_env();
            let client =
                build_http_client(&proxy_config).unwrap_or_else(|_| reqwest::Client::new());
            return download_torrent_to_magnet(&client, torrent_url).await;
        }
        Err(AppError::MetadataFetchError(format!(
            "RSS 条目 '{}' 没有 magnet 或 torrent URL",
            item.title
        )))
    }

    /// Resolve one item into a CloudDrive submission, skipping a torrent that
    /// another subscription already handed to CloudDrive.
    ///
    /// Deduplication is keyed on the normalized v1 BTIH and happens after the
    /// magnet is known but *before* `add_offline_files`, so the same torrent
    /// arriving through a second RSS feed creates exactly one offline task.
    /// Items without a valid v1 BTIH (v2-only or bare magnets) are submitted
    /// unchanged, as are items already handled by this subscription's own
    /// `item_hash` check.
    async fn resolve_and_submit(
        &self,
        db: &RssDatabase,
        subscription_id: i64,
        item: &RssItem,
        target_folder: &str,
        verbose: bool,
    ) -> Result<SubmitOutcome> {
        let magnet = self.resolve_magnet(item, verbose).await?;
        let info_hash = normalize_magnet_info_hash(&magnet);

        if let Some(info_hash) = info_hash.as_deref() {
            if let Some(owner) = db.info_hash_owner(info_hash)? {
                if owner != subscription_id {
                    return Ok(SubmitOutcome::Deduplicated {
                        info_hash: info_hash.to_string(),
                        owner,
                    });
                }
            }
        }

        if verbose {
            info!("提交 magnet 到 CloudDrive2");
        }

        self.cd_client
            .add_offline_files(vec![magnet], target_folder)
            .await?;
        Ok(SubmitOutcome::Submitted(info_hash))
    }
}

/// Outcome of resolving one RSS item into a CloudDrive submission.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SubmitOutcome {
    /// A new offline task was created; carries the normalized v1 BTIH if the
    /// magnet exposed one.
    Submitted(Option<String>),
    /// Another subscription already submitted this BTIH, so nothing was sent.
    Deduplicated { info_hash: String, owner: i64 },
}

fn normalize_magnet_info_hash(magnet: &str) -> Option<String> {
    let url = url::Url::parse(magnet).ok()?;
    url.query_pairs().find_map(|(key, value)| {
        key.eq_ignore_ascii_case("xt")
            .then(|| {
                value
                    .get(..9)
                    .filter(|prefix| prefix.eq_ignore_ascii_case("urn:btih:"))
            })
            .flatten()
            .and_then(|_| value.get(9..))
            .and_then(normalize_btih)
    })
}

fn normalize_btih(value: &str) -> Option<String> {
    if value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(value.to_ascii_lowercase());
    }
    if value.len() != 32 {
        return None;
    }

    let mut output = Vec::with_capacity(20);
    let mut bits = 0u8;
    let mut buffer = 0u32;
    for byte in value.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a',
            b'2'..=b'7' => byte - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    (output.len() == 20).then(|| output.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::{normalize_magnet_info_hash, RssProcessor};
    use crate::error::Result;
    use crate::rss::client::{proto, CloudDriveClientTrait};
    use crate::rss::db::RssDatabase;
    use crate::rss::http_client::HttpClientTrait;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct StaticHttp;

    #[async_trait]
    impl HttpClientTrait for StaticHttp {
        async fn get(&self, _: &str) -> Result<String> {
            Ok("<rss><channel><item><title>Legacy Episode</title><guid>legacy-item</guid><enclosure url=\"magnet:?xt=urn:btih:ABCDEF1234567890ABCDEF1234567890ABCDEF12\" /></item></channel></rss>".to_string())
        }
    }

    struct CountingCloud(Arc<AtomicUsize>);

    #[async_trait]
    impl CloudDriveClientTrait for CountingCloud {
        async fn login(&mut self, _: &str, _: &str) -> Result<String> {
            Ok(String::new())
        }

        async fn add_offline_files(&self, _: Vec<String>, _: &str) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn list_folder(&self, _: &str) -> Result<Vec<proto::CloudDriveFile>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn normalizes_hex_magnet_btih_without_retaining_trackers() {
        assert_eq!(
            normalize_magnet_info_hash(
                "magnet:?dn=Episode&xt=urn%3Abtih%3AABCDEF1234567890ABCDEF1234567890ABCDEF12&tr=https%3A%2F%2Fsecret.example"
            )
            .as_deref(),
            Some("abcdef1234567890abcdef1234567890abcdef12")
        );
        assert!(normalize_magnet_info_hash("magnet:?xt=urn:btih:not-a-hash").is_none());
        assert_eq!(
            normalize_magnet_info_hash("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
                .as_deref(),
            Some("0000000000000000000000000000000000000000")
        );
    }

    #[tokio::test]
    async fn backfills_legacy_info_hash_without_resubmitting_download() {
        let directory = tempfile::tempdir().unwrap();
        let db = RssDatabase::new(&directory.path().join("rss.db")).unwrap();
        let subscription_id = db
            .add_subscription("https://example.test/rss", None, "/source", 300)
            .unwrap();
        db.record_submitted_item(subscription_id, "legacy-item", "Legacy Episode", None)
            .unwrap();
        let submissions = Arc::new(AtomicUsize::new(0));
        let processor = RssProcessor::new(
            Arc::new(StaticHttp),
            Arc::new(CountingCloud(submissions.clone())),
        );

        assert_eq!(
            processor
                .process_subscription(
                    &db,
                    subscription_id,
                    "https://example.test/rss",
                    &None,
                    "/source",
                    false,
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(submissions.load(Ordering::SeqCst), 0);
        let task = db
            .list_download_tasks(subscription_id, None)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            task.info_hash.as_deref(),
            Some("abcdef1234567890abcdef1234567890abcdef12")
        );

        assert_eq!(
            processor
                .process_subscription(
                    &db,
                    subscription_id,
                    "https://example.test/rss",
                    &None,
                    "/source",
                    false,
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(submissions.load(Ordering::SeqCst), 0);
    }

    /// Feed client that always serves the same body, so each subscription can
    /// be driven with its own item set.
    struct FixedHttp(String);

    #[async_trait]
    impl HttpClientTrait for FixedHttp {
        async fn get(&self, _: &str) -> Result<String> {
            Ok(self.0.clone())
        }
    }

    /// BTIH shared by the cross-subscription duplication tests, in the mixed
    /// casing CloudDrive reports and the lowercase form the database stores.
    const SHARED_BTIH: &str = "ABCDEF1234567890ABCDEF1234567890ABCDEF12";
    const SHARED_BTIH_LOWER: &str = "abcdef1234567890abcdef1234567890abcdef12";

    /// Magnet link carrying exactly one v1 BTIH.
    fn btih_magnet(btih: &str) -> String {
        format!("magnet:?xt=urn:btih:{btih}")
    }

    /// Build a minimal RSS feed; each entry is `(guid, enclosure url)`.
    fn feed(entries: &[(&str, &str)]) -> String {
        let items = entries
            .iter()
            .map(|(guid, url)| {
                format!(
                    "<item><title>{guid}</title><guid>{guid}</guid><enclosure url=\"{url}\" /></item>"
                )
            })
            .collect::<String>();
        format!("<rss><channel>{items}</channel></rss>")
    }

    fn processor_for(feed_body: String, submissions: Arc<AtomicUsize>) -> RssProcessor {
        RssProcessor::new(
            Arc::new(FixedHttp(feed_body)),
            Arc::new(CountingCloud(submissions)),
        )
    }

    #[tokio::test]
    async fn same_btih_from_two_subscriptions_submits_offline_task_once() {
        let directory = tempfile::tempdir().unwrap();
        let db = RssDatabase::new(&directory.path().join("rss.db")).unwrap();
        let first = db
            .add_subscription("https://example.test/first.rss", None, "/first", 300)
            .unwrap();
        let second = db
            .add_subscription("https://example.test/second.rss", None, "/second", 300)
            .unwrap();

        let submissions = Arc::new(AtomicUsize::new(0));
        let magnet = btih_magnet(SHARED_BTIH);
        let first_processor = processor_for(
            feed(&[("first-entry", magnet.as_str())]),
            submissions.clone(),
        );
        let second_processor = processor_for(
            feed(&[("second-entry", magnet.as_str())]),
            submissions.clone(),
        );

        assert_eq!(
            first_processor
                .process_subscription(
                    &db,
                    first,
                    "https://example.test/first.rss",
                    &None,
                    "/first",
                    false,
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            second_processor
                .process_subscription(
                    &db,
                    second,
                    "https://example.test/second.rss",
                    &None,
                    "/second",
                    false,
                )
                .await
                .unwrap(),
            0
        );

        // The second feed sees the BTIH is already owned and submits nothing.
        assert_eq!(submissions.load(Ordering::SeqCst), 1);
        assert_eq!(db.info_hash_owner(SHARED_BTIH_LOWER).unwrap(), Some(first));
        let tasks = db.list_download_tasks(first, None).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].info_hash.as_deref(), Some(SHARED_BTIH_LOWER));

        // Both items are marked processed so neither feed retries the entry,
        // but the deduplicated subscription must not own a download task for
        // a torrent another subscription submitted.
        assert!(db.is_item_processed(first, "first-entry").unwrap());
        assert!(db.is_item_processed(second, "second-entry").unwrap());
        assert!(db.list_download_tasks(second, None).unwrap().is_empty());

        // A later scheduler pass stays quiet for both subscriptions.
        assert_eq!(
            first_processor
                .process_subscription(
                    &db,
                    first,
                    "https://example.test/first.rss",
                    &None,
                    "/first",
                    false,
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            second_processor
                .process_subscription(
                    &db,
                    second,
                    "https://example.test/second.rss",
                    &None,
                    "/second",
                    false,
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(submissions.load(Ordering::SeqCst), 1);
    }

    /// Existing contract, deliberately unchanged: one subscription is still
    /// deduplicated by `item_hash` alone, so two entries with distinct guids
    /// but the same BTIH are both submitted (the cross-subscription BTIH rule
    /// never overrides the per-subscription behavior). A second pass submits
    /// nothing because both item hashes are already recorded.
    #[tokio::test]
    async fn same_subscription_duplicate_btih_keeps_item_hash_dedupe() {
        let directory = tempfile::tempdir().unwrap();
        let db = RssDatabase::new(&directory.path().join("rss.db")).unwrap();
        let subscription = db
            .add_subscription("https://example.test/repost.rss", None, "/source", 300)
            .unwrap();

        let submissions = Arc::new(AtomicUsize::new(0));
        let magnet = btih_magnet(SHARED_BTIH);
        let processor = processor_for(
            feed(&[
                ("episode-1", magnet.as_str()),
                ("episode-1-repost", magnet.as_str()),
            ]),
            submissions.clone(),
        );

        assert_eq!(
            processor
                .process_subscription(
                    &db,
                    subscription,
                    "https://example.test/repost.rss",
                    &None,
                    "/source",
                    false,
                )
                .await
                .unwrap(),
            2
        );
        assert_eq!(submissions.load(Ordering::SeqCst), 2);
        assert_eq!(db.list_processed_items(subscription).unwrap().len(), 2);

        assert_eq!(
            processor
                .process_subscription(
                    &db,
                    subscription,
                    "https://example.test/repost.rss",
                    &None,
                    "/source",
                    false,
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(submissions.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn items_without_a_v1_btih_are_never_deduplicated() {
        let directory = tempfile::tempdir().unwrap();
        let db = RssDatabase::new(&directory.path().join("rss.db")).unwrap();
        let first = db
            .add_subscription("https://example.test/v2-only.rss", None, "/first", 300)
            .unwrap();
        let second = db
            .add_subscription("https://example.test/bare.rss", None, "/second", 300)
            .unwrap();

        let submissions = Arc::new(AtomicUsize::new(0));
        // No `xt=urn:btih:` at all: a bare magnet and a magnet whose xt is a
        // v2 multihash both normalize to "no v1 BTIH".
        let first_processor = processor_for(
            feed(&[("v2-entry", "magnet:?dn=Show&amp;xt=urn:btmh:1220caf1")]),
            submissions.clone(),
        );
        let second_processor = processor_for(
            feed(&[("bare-entry", "magnet:?dn=Show")]),
            submissions.clone(),
        );

        assert_eq!(
            first_processor
                .process_subscription(
                    &db,
                    first,
                    "https://example.test/v2-only.rss",
                    &None,
                    "/first",
                    false,
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            second_processor
                .process_subscription(
                    &db,
                    second,
                    "https://example.test/bare.rss",
                    &None,
                    "/second",
                    false,
                )
                .await
                .unwrap(),
            1
        );

        assert_eq!(submissions.load(Ordering::SeqCst), 2);
        assert_eq!(db.info_hash_owner("").unwrap(), None);
        assert!(db
            .list_download_tasks(first, None)
            .unwrap()
            .first()
            .unwrap()
            .info_hash
            .is_none());
    }
}
