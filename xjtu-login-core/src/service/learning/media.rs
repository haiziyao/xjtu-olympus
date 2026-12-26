//! LMS owns the authenticated lookup. RMS receives a short ticket, never the LMS client.
use super::{Auth, Learning, Value, lms_url, registry, text};
use crate::{
    AccessMode, AccessPolicy, http,
    service::{Error, Result},
};
use reqwest::{Client, Method};
use std::{sync::Arc, time::Duration};
use url::Url;

/// 单个活动的回放元数据。不会返回播放器地址或临时令牌。
#[derive(Debug, serde::Serialize)]
pub struct Replay {
    pub activity_id: u64,
    pub title: Option<String>,
    pub videos: Vec<ReplayVideo>,
}

/// 未提供的属性保留为 None，不把未知大小或声轨状态解释为零或否。
#[derive(Debug, serde::Serialize)]
pub struct ReplayVideo {
    pub label: Option<String>,
    pub size: Option<u64>,
    pub mute: Option<bool>,
    pub best_audio: Option<bool>,
}

/// 已核对目标站点的临时附件引用。刻意不实现 Debug、Display 和 Serialize。
pub struct Attachment {
    pub upload_id: u64,
    pub mode: AccessMode,
    location: Url,
}

impl Attachment {
    /// 仅供本次打开附件使用。临时地址勿记录、缓存或附加学堂凭据。
    pub fn temporary_url(&self) -> &Url {
        &self.location
    }
}

fn trusted(url: &Url, origin: &str) -> bool {
    http::origin_is(url, origin) && url.fragment().is_none() && url.path() != "/"
}

fn attachment(upload_id: u64, mode: AccessMode, location: Url) -> Result<Attachment> {
    let original = match mode {
        AccessMode::Direct => location,
        AccessMode::WebVpn => crate::logical_url(&location)?,
    };
    if !trusted(&original, "https://media.xjtu.edu.cn") {
        return Err(Error::Schema("学堂附件目标"));
    }
    Ok(Attachment {
        upload_id,
        mode,
        location: crate::webvpn::address(mode, &original)?,
    })
}

fn player_ticket(player: &Value) -> Result<String> {
    let url = player["url"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|u| http::origin_is(u, "https://rms-v5.xjtu.edu.cn") && u.fragment().is_none())
        .ok_or(Error::Schema("学堂播放器来源"))?;
    let mut tokens = url.query_pairs().filter(|(k, _)| k == "token");
    match (tokens.next(), tokens.next()) {
        (Some((_, t)), None) if !t.trim().is_empty() => Ok(t.into_owned()),
        _ => Err(Error::Schema("学堂播放器授权")),
    }
}

fn capture_url(activity: &Value) -> Result<Url> {
    if activity["type"] != "lesson" {
        return Err(Error::Input("需要课程回放活动 ID"));
    }
    let code = activity
        .pointer("/lesson_resource/properties/replay_code")
        .or_else(|| activity.pointer("/data/external_live_detail/replay_id"))
        .and_then(text)
        .filter(|s| {
            s.len() <= 200
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or(Error::Schema("课程回放编号"))?;
    let template = registry::read_url(109, Auth::Rms)?;
    let url = Url::parse(&template.replace("{replay}", &code))
        .map_err(|_| Error::Schema("课程回放目标"))?;
    if !registry::operation(109).permits(Auth::Rms, &Method::GET, &url) {
        return Err(Error::Authorization("课程回放"));
    }
    Ok(url)
}

fn replay_videos(body: &Value) -> Result<Vec<ReplayVideo>> {
    let items = body
        .pointer("/data/lesson_videos")
        .or_else(|| body.get("lesson_videos"))
        .and_then(Value::as_array)
        .ok_or(Error::Schema("课程回放列表"))?;
    items
        .iter()
        .map(|item| {
            let valid = item
                .get("download_url")
                .or_else(|| item.get("downloadUrl"))
                .and_then(Value::as_str)
                .and_then(|s| Url::parse(s).ok())
                .is_some_and(|u| trusted(&u, "https://review-class.xjtu.edu.cn"));
            if !valid {
                return Err(Error::Schema("课程回放媒体源"));
            }
            Ok(ReplayVideo {
                label: text(&item["label"]).or_else(|| text(&item["name"])),
                size: item["size"].as_u64(),
                mute: item["mute"].as_bool(),
                best_audio: item["is_best_audio"]
                    .as_bool()
                    .or_else(|| item["isBestAudio"].as_bool()),
            })
        })
        .collect()
}

fn rms_client() -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .https_only(true)
        .timeout(Duration::from_secs(15))
        .user_agent("xjtu-login-core")
        .build()
        .map_err(|_| crate::Error::Transport.into())
}

async fn rms_json(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = http::send(request, "课程回放").await?;
    let bytes = http::body(response, "课程回放", 2 * 1024 * 1024).await?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Schema("课程回放"))
}

impl Learning<'_> {
    /// 只读取附件响应头，校验并保留当前通道对应的媒体地址。不跟随跳转或下载文件。
    pub async fn attachment(&self, upload_id: u64) -> Result<Attachment> {
        let response = self.0.client().get(lms_url(107, upload_id)?).send().await?;
        if response.status() != reqwest::StatusCode::FOUND {
            return Err(crate::Error::Http("学堂附件跳转", response.status()).into());
        }
        let mode = *response
            .extensions()
            .get::<AccessMode>()
            .ok_or(Error::UnsupportedRoute)?;
        attachment(upload_id, mode, http::location(&response)?)
    }

    /// 通过课次活动 ID 查询回放元数据。仅支持直连，不会播放或下载媒体。
    pub async fn replay(&self, lesson_id: u64) -> Result<Replay> {
        if self.0.policy == AccessPolicy::WebVpn {
            return Err(Error::UnsupportedRoute);
        }
        let route = self.0.ctx.route(AccessMode::Direct);
        let still_current = || {
            if Arc::ptr_eq(&route, &self.0.ctx.route(AccessMode::Direct)) {
                Ok(())
            } else {
                Err(Error::Request(crate::Error::SessionExpired))
            }
        };
        let detail = self.activity(lesson_id).await?;
        let target = capture_url(&detail)?;
        // OP-048 already authenticated this generation. Do not replay a ticket request.
        let player = self
            .0
            .client()
            .bind(AccessMode::Direct, &route)
            .get(lms_url(106, lesson_id)?)
            .query(&[("from_page", "course")])
            .header("X-Requested-With", "XMLHttpRequest")
            .send_json()
            .await?;
        let ticket = player_ticket(&player)?;
        let client = rms_client()?;
        still_current()?;
        let exchanged = rms_json(
            client
                .get(registry::read_url(108, Auth::ShortTicket)?)
                .query(&[("token", ticket)]),
        )
        .await?;
        let token = exchanged["data"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .ok_or(Error::Authorization("课程回放换票"))?;
        still_current()?;
        let body = rms_json(
            client
                .get(target)
                .query(&[("lesson_activity_id", lesson_id)])
                .bearer_auth(token),
        )
        .await?;
        still_current()?;
        Ok(Replay {
            activity_id: lesson_id,
            title: text(&detail["title"]),
            videos: replay_videos(&body)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_accept_single_ticket_on_rms_origin() {
        for url in [
            "https://rms-v5.xjtu.edu.cn/play?token=A&token=B",
            "https://rms-v5.xjtu.edu.cn.invalid/play?token=A",
            "http://rms-v5.xjtu.edu.cn/play?token=A",
            "https://foo@rms-v5.xjtu.edu.cn/play?token=A",
            "https://rms-v5.xjtu.edu.cn:999/play?token=A",
            "https://rms-v5.xjtu.edu.cn/play?token=",
        ] {
            assert!(player_ticket(&json!({"url":url})).is_err());
        }
        assert_eq!(
            player_ticket(&json!({"url":"https://rms-v5.xjtu.edu.cn/play?token=A%2BB"})).unwrap(),
            "A+B"
        );
    }

    #[test]
    fn capture_code_cannot_escape_its_path_segment() {
        for code in ["", "../../admin", "a/b", "a?b", "foo%2Fbar", "a#b"] {
            assert!(
                capture_url(
                    &json!({"type":"lesson","lesson_resource":{"properties":{"replay_code":code}}})
                )
                .is_err()
            );
        }
        let u =
            capture_url(&json!({"type":"lesson","data":{"external_live_detail":{"replay_id":42}}}))
                .unwrap();
        assert!(u.path().ends_with("/captures/42"));
    }

    #[test]
    fn replay_metadata_drops_signed_address() {
        let body = json!({"data":{"lesson_videos":[{"name":"A", "downloadUrl":"https://review-class.xjtu.edu.cn/example?sig=hidden"}]}});
        let videos = replay_videos(&body).unwrap();
        assert_eq!(videos[0].label.as_deref(), Some("A"));
        assert_eq!(videos[0].size, None);
        assert!(!serde_json::to_string(&videos).unwrap().contains("hidden"));
        assert!(
            replay_videos(&json!({"lesson_videos":[{"download_url":"https://invalid.test/a"}]}))
                .is_err()
        );
    }

    #[test]
    fn attachment_target_matches_transport() {
        let media = Url::parse("https://media.xjtu.edu.cn/object").unwrap();
        let proxy = crate::webvpn::address(AccessMode::WebVpn, &media).unwrap();
        for location in [media, proxy.clone()] {
            let file = attachment(1, AccessMode::WebVpn, location).unwrap();
            assert_eq!(file.temporary_url(), &proxy);
        }
        assert!(attachment(1, AccessMode::Direct, proxy).is_err());
        let wrong = Url::parse("https://media.xjtu.edu.cn.invalid/object").unwrap();
        assert!(attachment(1, AccessMode::WebVpn, wrong).is_err());
    }
}
