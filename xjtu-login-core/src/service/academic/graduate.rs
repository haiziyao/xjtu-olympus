//! OP-102 只在显式选择研究生身份后读取 GMIS。授权回调与成绩页必须全程 HTTPS。
use super::{Auth, Error, Grade, Result, Services, read_url};
use crate::{
    AccessMode, AccessPolicy, Requester, auth,
    http::{body, origin_is},
    routing::Choice,
};
use scraper::{Html, Selector};
use std::sync::{Arc, LazyLock};
use url::Url;

const ENTRY: &str = "https://org.xjtu.edu.cn/openplatform/oauth/authorize?appId=1036&state=xjtu&redirectUri=http%3A%2F%2Fgmis.xjtu.edu.cn%2Fpyxx%2Fsso%2Flogin&responseType=code&scope=user_info";
const HOST: &str = "https://gmis.xjtu.edu.cn";
const CALLBACK: &str = "/pyxx/sso/login";
const LABEL: &str = "研究生成绩";

fn code(url: &Url) -> Option<String> {
    let mut values = url.query_pairs().filter(|(key, _)| key == "code");
    let value = values.next()?.1;
    (values.next().is_none()
        && (1..=512).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then(|| value.into_owned())
}

pub(crate) fn gmis_redirect(entry: &Url, target: &Url) -> bool {
    entry.as_str() == ENTRY
        && origin_is(target, HOST)
        && target.fragment().is_none()
        && match target.path() {
            CALLBACK => target.query_pairs().count() == 1 && code(target).is_some(),
            "/" | "/pyxx/" | "/pyxx" | "/pyxx/pygl/xscjcx/index" => target.query().is_none(),
            _ => false,
        }
}

fn redirect(next: &mut Url, exchanged: &mut bool) -> crate::Result<()> {
    // 授权码只能提交一次。到达 GMIS 后不再跟随离站跳转。
    if *exchanged && (!origin_is(next, HOST) || next.path() == CALLBACK) {
        return Err(crate::Error::UnsupportedRoute);
    }
    if origin_is(next, "http://org.xjtu.edu.cn") {
        next.set_scheme("https")
            .map_err(|_| crate::Error::UnsupportedRoute)?;
    }
    if origin_is(next, "https://org.xjtu.edu.cn")
        && (!next.path().starts_with("/openplatform/")
            || next.query_pairs().any(|(k, v)| {
                (k == "appId" && v != "1036")
                    || (k == "redirectUri" && v != "http://gmis.xjtu.edu.cn/pyxx/sso/login")
            }))
    {
        return Err(crate::Error::UnsupportedRoute);
    }
    if origin_is(next, "http://gmis.xjtu.edu.cn")
        || origin_is(next, HOST) && next.path() == CALLBACK
    {
        if next.path() != CALLBACK || next.fragment().is_some() {
            return Err(crate::Error::UnsupportedRoute);
        }
        let token = code(next).ok_or(crate::Error::UnsupportedRoute)?;
        *next = Url::parse("https://gmis.xjtu.edu.cn/pyxx/sso/login").unwrap();
        next.query_pairs_mut().append_pair("code", &token);
        *exchanged = true;
    }
    Ok(())
}

async fn fetch(client: &Requester) -> Result<Option<String>> {
    let response = client.get(read_url(102, Auth::Gmis)?).send().await?;
    if response.status().is_redirection() || response.status() == 401 {
        return Ok(None);
    }
    let bytes = body(response, LABEL, 4 * 1024 * 1024).await?;
    let html = String::from_utf8(bytes).map_err(|_| Error::Schema(LABEL))?;
    if html.contains("统一身份认证") || html.contains("name=\"execution\"") {
        return Ok(None);
    }
    Ok(Some(html))
}

pub(super) async fn grades(svc: &Services, filter: Option<&str>) -> Result<Vec<Grade>> {
    if !svc.graduate || svc.policy == AccessPolicy::WebVpn {
        return Err(Error::UnsupportedRoute);
    }
    let ctx = &svc.ctx;
    let mode = AccessMode::Direct;
    let route = ctx.route(mode);
    let client = ctx.requester().bind(mode, &route);
    let _guard = route.cas.lock().await;
    if !Arc::ptr_eq(&route, &ctx.route(mode)) {
        return Err(crate::Error::SessionExpired.into());
    }
    if let Some(html) = fetch(&client).await? {
        return parse(&html, filter);
    }
    let mut exchanged = false;
    for pass in 0..2 {
        let landing = auth::follow(
            &route.client,
            &route.client,
            ctx,
            &mut Choice::fixed(mode),
            Url::parse(ENTRY).unwrap(),
            None,
            |next| redirect(next, &mut exchanged),
        )
        .await?;
        match landing {
            auth::Landing::Page(url) if origin_is(&url, HOST) => break,
            auth::Landing::Page(url) if pass == 0 && origin_is(&url, "https://org.xjtu.edu.cn") => {
                continue;
            }
            _ => return Err(Error::Authorization(LABEL)),
        }
    }
    let html = fetch(&client).await?.ok_or(Error::Authorization(LABEL))?;
    parse(&html, filter)
}

fn term_id(label: &str) -> String {
    static LABEL_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^([0-9]{4})(?:-([0-9]{4}))?(?:学年)?(?:-([1-4])|([秋春])(?:季)?(?:学期)?|第([一二12])学期)$").unwrap()
    });
    let Some(m) = LABEL_RE.captures(label.trim()) else {
        return String::new();
    };
    let year = m[1].parse::<u32>().unwrap();
    if !(2000..=2100).contains(&year)
        || m.get(2)
            .is_some_and(|v| v.as_str() != (year + 1).to_string())
    {
        return String::new();
    }
    let index = if let Some(code) = m.get(3) {
        code.as_str()
    } else if matches!(
        m.get(4).or(m.get(5)).map(|v| v.as_str()),
        Some("一" | "1" | "秋")
    ) {
        "1"
    } else {
        "2"
    };
    let start = if m.get(2).is_none() && m.get(4).is_some() && index == "2" {
        year - 1
    } else {
        year
    };
    format!("{start}-{}-{index}", start + 1)
}

fn parse(html: &str, filter: Option<&str>) -> Result<Vec<Grade>> {
    let doc = Html::parse_document(html);
    let tables = Selector::parse("table#sample-table-1").unwrap();
    let row = Selector::parse("tr").unwrap();
    let cell = Selector::parse("td").unwrap();
    let mut out = Vec::new();
    let mut seen = false;
    for (i, table) in doc.select(&tables).enumerate() {
        let mut records = table.select(&row);
        let header = records
            .next()
            .ok_or(Error::Schema(LABEL))?
            .text()
            .collect::<String>();
        if !header.contains("成绩") {
            return Err(Error::Schema(LABEL));
        }
        seen = true;
        let practice = i == 2 || header.contains("环节名称");
        for record in records {
            let columns: Vec<_> = record
                .select(&cell)
                .map(|v| {
                    v.text()
                        .collect::<String>()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            if columns.len() < if practice { 4 } else { 5 } {
                return Err(Error::Schema(LABEL));
            }
            let term = if practice {
                String::new()
            } else {
                term_id(&columns[2])
            };
            let score = &columns[if practice { 2 } else { 3 }];
            if columns[0].is_empty() || score.is_empty() || filter.is_some_and(|t| t != term) {
                continue;
            }
            out.push(Grade {
                course: columns[0].clone(),
                code: None,
                term,
                credits: columns[1].parse::<f64>().ok().filter(|n| n.is_finite()),
                score: Some(score.clone()),
                gpa: None,
                passed: None,
            });
        }
    }
    if !seen {
        return Err(Error::Schema(LABEL));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_upgrades_only_the_fixed_code_endpoint() {
        let entry = Url::parse(ENTRY).unwrap();
        let mut target =
            Url::parse("http://gmis.xjtu.edu.cn/pyxx/sso/login?state=xjtu&code=example").unwrap();
        assert!(!gmis_redirect(&entry, &target));
        let mut exchanged = false;
        redirect(&mut target, &mut exchanged).unwrap();
        assert!(redirect(&mut target, &mut exchanged).is_err());
        assert_eq!(
            target.as_str(),
            "https://gmis.xjtu.edu.cn/pyxx/sso/login?code=example"
        );
        assert!(gmis_redirect(&entry, &target));
        assert!(!gmis_redirect(&target, &target));
        for raw in [
            "http://gmis.xjtu.edu.cn/pyxx/other?code=a",
            "http://gmis.xjtu.edu.cn/pyxx/sso/login?code=a&code=b",
            "http://gmis.xjtu.edu.cn/pyxx/sso/login?code=%2F",
        ] {
            assert!(redirect(&mut Url::parse(raw).unwrap(), &mut false).is_err());
        }
    }

    #[test]
    fn filters_terms_without_inventing_scores_or_gpa() {
        let page = r#"<table id="sample-table-1"><tr><th>学期 成绩</th></tr>
            <tr><td>示例</td><td>1</td><td>2024秋</td><td>80</td><td></td></tr>
            <tr><td>空白</td><td>1</td><td>2024秋</td><td></td><td></td></tr>
            <tr><td>另一门</td><td>3</td><td>2025春</td><td>优秀</td><td></td></tr></table>
            <table id="sample-table-1"><tr><th>环节名称 成绩</th></tr>
            <tr><td>活动</td><td>1</td><td>通过</td><td></td></tr></table>"#;
        let all = parse(page, None).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all[0].gpa.is_none());
        assert_eq!(all[0].term, "2024-2025-1");
        assert_eq!(all[2].term, "");
        let filtered = parse(page, Some("2024-2025-2")).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].course, "另一门");
        assert!(parse("<form>登录</form>", None).is_err());
        assert_eq!(term_id("2024-2025学年第二学期"), "2024-2025-2");
        assert_eq!(term_id("2025-2026-1"), "2025-2026-1");
        assert_eq!(term_id("2025-2027学年春季学期"), "");
    }
}
