//! Only return short school notices. Never expose a response, URL, script or form.
use super::*;

// A dedicated server warning can be as short as “操作超时” and may
// contain a deadline. Don't require it to mention the word “预约”.
fn reason(raw: &str, dedicated: bool) -> Option<String> {
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.trim_matches(['×', ' ', '\u{200b}', '\u{feff}']);
    // Keep a complete business reason when the notice appends a help line.
    // All remaining text still goes through the usual privacy checks.
    let text = text
        .split_once("如有问题")
        .filter(|(prefix, suffix)| {
            prefix.trim_end().ends_with(['。', '！', '!']) && suffix.contains("联系")
        })
        .map_or(text, |(prefix, _)| prefix.trim_end());
    if text.is_empty() || text.chars().count() > 150 || text.contains("成功") {
        return None;
    }
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)[<>@\\]|[0-9]{6}|[a-z0-9_-]{12}|://|www\.|[a-z]+\.[a-z]+|cookie|token|密码|令牌|学号|姓名|身份证|验证码|手机号|账号").unwrap()
    });
    if PRIVATE.is_match(text) || !text.chars().any(|c| ('一'..='龥').contains(&c)) {
        return None;
    }
    static NEGATIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("失败|不能|不可|无法|不允许|不在|不符合|不支持|禁止|限制|暂停|超时|超出|超过|已被|已占|占用|已有|已经预约|已预约|尚未|未开放|未到|请先|请勿|重复|无权|无效|未入馆|黑名单|已满|已关闭|已过|已达|已停|已锁|已封|已取消|才能|方可|暂不|未开|违约|闭馆").unwrap()
    });
    static TOPIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("预约|座位|座号|违约|入馆|离馆|换座|签退|签到|选座|退座|黑名单|暂离|闭馆|开馆|读者|校园网").unwrap()
    });
    (dedicated || (TOPIC.is_match(text) && NEGATIVE.is_match(text))).then(|| text.to_owned())
}

pub(super) fn parse(body: &str) -> Option<String> {
    extract(body, false)
}

pub(super) fn flash(body: &str) -> Option<String> {
    extract(body, true)
}

fn extract(body: &str, flash_only: bool) -> Option<String> {
    if let Ok(json) = serde_json::from_str::<Value>(body) {
        return ["message", "msg", "error", "detail"]
            .iter()
            .find_map(|key| reason(json[*key].as_str()?, false));
    }
    if !body.contains('<') {
        return reason(body, false);
    }
    let doc = Html::parse_document(body);
    let sel = |s| Selector::parse(s).unwrap();
    if doc.select(&sel("input[type=password]")).next().is_some() {
        return None;
    }
    // Flash notices have priority over the site's ordinary instructions and history.
    for (kind,query) in [
        ".alert:not(.alert-success),[role=alert]:not(.alert-success),.alert-danger,.alert-warning,.alert-error",
        ".error,.messages li,.message,#message,.notice,.msg",
        "h1,h2,h3,h4,h5,p,center,div,span",
    ].into_iter().take(if flash_only {2} else {3}).enumerate() {
        let mut found = None;
        for el in doc.select(&sel(query)) {
            if el
                .ancestors()
                .filter_map(scraper::ElementRef::wrap)
                .chain([el])
                .any(|a| {
                    matches!(
                        a.value().name(),
                        "nav" | "footer" | "form" | "template" | "script" | "style"
                    ) || a.value().classes().any(|c| {
                        matches!(
                            c,
                            "well"
                                | "notwell"
                                | "cta-contents"
                                | "cta-button"
                                | "modal"
                                | "help"
                                | "rules"
                                | "hidden"
                        )
                    })
                })
            {
                continue;
            }
            if el
                .select(&sel(
                    "script,style,form,.well,.notwell,.cta-button,.rules,.help",
                ))
                .next()
                .is_some()
            {
                continue;
            }
            let text = el.text().collect::<String>();
            if let Some(msg) = reason(&text, kind == 0) {
                if found.as_ref().is_some_and(|prior| prior != &msg) {
                    return None;
                }
                found = Some(msg);
            }
        }
        if found.is_some() {
            return found;
        }
    }
    if flash_only {
        return None;
    }
    static ALERT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)^\s*(?:window\.)?alert\(\s*['"]([^'"<>]{1,150})['"]\s*\)"#).unwrap()
    });
    doc.select(&sel("script"))
        .find_map(|el| reason(ALERT.captures(&el.inner_html())?.get(1)?.as_str(), true))
}

pub(super) async fn read(mut response: reqwest::Response) -> Option<String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 512 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    parse(std::str::from_utf8(&bytes).ok()?)
}
