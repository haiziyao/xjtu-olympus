//! Desktop and mobile share discovery endpoints, but not version numbers or binaries.
use reqwest::Url;
use serde_json::{Value, json};
use std::time::Duration;

const FEEDS: [&str; 2] = [
    "https://xjtu-launcher.cn/download/v0.0.0/Charon-latest.json",
    "https://github.com/haiziyao/xjtu-olympus/releases/latest/download/latest.json",
];

fn version(s: &str) -> Option<[u32; 3]> {
    s.split('.')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()
}

fn allowed(platform: &str, s: &str) -> bool {
    let Ok(url) = Url::parse(s) else { return false };
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let path = url.path();
    match (platform, url.host_str()) {
        ("ios", Some("apps.apple.com")) => path.contains("/app/"),
        ("ios", Some("testflight.apple.com")) => path.starts_with("/join/"),
        ("android", Some("github.com")) => {
            path.starts_with("/haiziyao/xjtu-olympus/releases/download/") && path.ends_with(".apk")
        }
        ("android", Some("xjtu-launcher.cn")) => {
            path.starts_with("/download/") && path.ends_with(".apk")
        }
        _ => false,
    }
}

fn parse(feed: &Value, platform: &str, current: &str) -> Option<Value> {
    let item = &feed["mobile"][platform];
    let latest = item["version"].as_str()?;
    let url = item["url"].as_str()?;
    if !allowed(platform, url) {
        return None;
    }
    if version(latest)? > version(current)? {
        Some(json!({"message":format!("发现新版本 {latest}"), "url":url}))
    } else {
        Some(json!({"message":format!("当前已是最新版本 {current}")}))
    }
}

pub fn check_update(platform: &str, current: &str) -> String {
    super::RT.block_on(async {
        let mut missing = false;
        if let Ok(client) = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(10))
            .build()
        {
            for feed in FEEDS {
                let Ok(mut response) = client.get(feed).send().await else {
                    continue;
                };
                if !response.status().is_success() {
                    continue;
                }
                let mut data = Vec::new();
                loop {
                    match response.chunk().await {
                        Ok(Some(bytes)) if data.len() + bytes.len() <= 128 * 1024 => {
                            data.extend_from_slice(&bytes)
                        }
                        Ok(None) => {
                            if let Ok(doc) = serde_json::from_slice::<Value>(&data) {
                                if let Some(reply) = parse(&doc, platform, current) {
                                    return reply.to_string();
                                }
                                missing |= doc["platforms"].is_object()
                                    && doc["mobile"][platform].is_null();
                            }
                            break;
                        }
                        _ => break,
                    }
                }
            }
        }
        let msg = if missing {
            "暂未发布此平台的更新"
        } else {
            "检查更新失败，请稍后重试"
        };
        json!({"message":format!("当前版本 {current}，{msg}")}).to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_versions_and_trusted_destinations() {
        let mut manifest = json!({"version":"90.0.0","platforms":{}});
        assert!(parse(&manifest, "ios", "0.1.0").is_none());
        manifest["mobile"] =
            json!({"ios":{"version":"0.1.10","url":"https://testflight.apple.com/join/abc"}});
        assert!(parse(&manifest, "ios", "0.1.9").unwrap()["url"].is_string());
        assert!(parse(&manifest, "ios", "0.1.10").unwrap()["url"].is_null());
        assert!(parse(&manifest, "android", "0.1.9").is_none());
        assert!(!allowed(
            "android",
            "https://github.com/other/project/releases/download/1/a.apk"
        ));
        assert!(!allowed("ios", "https://apps.apple.com.example.org/app/1"));
    }
}
