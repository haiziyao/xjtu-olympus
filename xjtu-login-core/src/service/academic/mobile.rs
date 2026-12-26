//! OP-023 只读取移动教务成绩。与教务系统共享 Grade 类型，各自保留原始学期代码。
use super::{
    Auth, Error, Grade, MobileGradesQuery, Result, Services, Value, json, number, read_url,
    required, term_code, text,
};
use crate::{AccessMode, AccessPolicy, SsoGrant, SsoSite};
use url::{Url, form_urlencoded};

fn extract_token(target: &Url) -> Result<String> {
    let denied = Error::Authorization("移动教务回调");
    if !SsoSite::JwApp.accepts(target) {
        return Err(denied);
    }
    let fragment = target
        .fragment()
        .and_then(|s| s.split_once('?'))
        .map_or("", |(_, query)| query);
    let mut tokens = target
        .query_pairs()
        .chain(form_urlencoded::parse(fragment.as_bytes()))
        .filter_map(|(key, val)| (key == "token").then_some(val));
    let token = tokens.next().ok_or_else(|| denied.clone())?;
    if tokens.next().is_some()
        || token.is_empty()
        || token.len() > 8192
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(denied);
    }
    Ok(token.into_owned())
}

pub(in crate::service) async fn exchange_jwapp(svc: &Services, grant: SsoGrant) -> Result<String> {
    if grant.mode != AccessMode::Direct || svc.policy == AccessPolicy::WebVpn {
        return Err(Error::UnsupportedRoute);
    }
    extract_token(&grant.callback)
}

impl MobileGradesQuery<'_> {
    pub(super) async fn run(self) -> Result<Vec<Grade>> {
        let term = self.term.as_deref().map(term_code).transpose()?;
        if self.svc.graduate {
            return Err(Error::Unsupported("研究生移动教务"));
        }
        if self.svc.policy == AccessPolicy::WebVpn {
            return Err(Error::UnsupportedRoute);
        }
        let url = read_url(23, Auth::JwApp)?;
        let token = self.svc.site_token(SsoSite::JwApp).await?;
        let response = token
            .read(|client, value| {
                client
                    .post(url)
                    .header("Authorization", value)
                    .json(&json!({"termCode":"*"}))
            })
            .await?;
        parse(&response, term)
    }
}

fn split_course(raw: &str) -> (&str, Option<String>) {
    let raw = raw.trim();
    for (open, close) in [('(', ')'), ('（', '）')] {
        if let Some((name, code)) = raw.strip_suffix(close).and_then(|s| s.rsplit_once(open))
            && !code.is_empty()
            && code.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return (name.trim_end(), Some(code.into()));
        }
    }
    (raw, None)
}

fn parse(response: &Value, filter: Option<&str>) -> Result<Vec<Grade>> {
    let code = text(&response["code"])
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or(Error::Schema("移动教务业务码"))?;
    match code {
        200 => (),
        401 | 403 => return Err(Error::Authorization("移动教务")),
        _ => {
            return Err(Error::Business {
                operation: "移动成绩",
                code,
            });
        }
    }
    let terms = response["data"]["termScoreList"]
        .as_array()
        .ok_or(Error::Schema("移动教务学期"))?;
    let mut grades = Vec::new();
    for group in terms {
        let term = required(group, "termCode")?;
        if filter.is_some_and(|expected| expected != term) {
            continue;
        }
        let courses = group["scoreList"]
            .as_array()
            .ok_or(Error::Schema("移动教务成绩"))?;
        for course in courses {
            let raw = course["courseName"]
                .as_str()
                .ok_or(Error::Schema("courseName"))?;
            let (name, code) = split_course(raw);
            if name.is_empty() {
                return Err(Error::Schema("courseName"));
            }
            let score = course.get("score").ok_or(Error::Schema("score"))?;
            grades.push(Grade {
                course: name.to_owned(),
                code,
                term: term.clone(),
                score: text(score),
                credits: number(&course["coursePoint"]),
                passed: course["passFlag"].as_bool(),
                gpa: number(&course["gpa"]),
            });
        }
    }
    Ok(grades)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_requires_single_safe_token_on_trusted_origin() {
        for suffix in ["?token=abc_12-Z.d", "#/home?token=abc_12-Z.d"] {
            let url = Url::parse(&format!("https://jwapp.xjtu.edu.cn/app/index{suffix}")).unwrap();
            assert_eq!(extract_token(&url).unwrap(), "abc_12-Z.d");
        }
        for address in [
            "http://jwapp.xjtu.edu.cn/app/index?token=a",
            "https://jwapp.xjtu.edu.cn.evil.invalid/app/index?token=a",
            "https://x@jwapp.xjtu.edu.cn/app/index?token=a",
            "https://jwapp.xjtu.edu.cn/app/index?token=%0A",
            "https://jwapp.xjtu.edu.cn/app/index?token=a#/foo?token=b",
            "https://jwapp.xjtu.edu.cn/app/index?token=",
        ] {
            assert!(extract_token(&Url::parse(address).unwrap()).is_err());
        }
    }

    #[test]
    fn preserves_duplicate_names_grading_scales_and_term_boundaries() {
        let input = json!({"code":200,"data":{"termScoreList":[
            {"termCode":"A","scoreList":[{"courseName":"示例（TEST1）","score":"优秀","passFlag":true}]},
            {"termCode":"B","scoreList":[
              {"courseName":"示例(TEST2)","score":0,"coursePoint":"1.5","gpa":0,"passFlag":false},
              {"courseName":"示例(下)","score":null}
            ]}
        ]}});
        let grades = parse(&input, None).unwrap();
        assert_eq!(grades.len(), 3);
        assert_eq!(grades[0].course, "示例");
        assert_eq!(grades[0].code.as_deref(), Some("TEST1"));
        assert_eq!(grades[0].score.as_deref(), Some("优秀"));
        assert_eq!(grades[0].gpa, None);
        assert_eq!(grades[0].passed, Some(true));
        let selected = parse(&input, Some("B")).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].term, "B");
        assert_eq!(selected[0].code.as_deref(), Some("TEST2"));
        assert_eq!(selected[0].credits, Some(1.5));
        assert_eq!(selected[0].score.as_deref(), Some("0"));
        assert_eq!(selected[0].passed, Some(false));
        assert_eq!(selected[1].course, "示例(下)");
        assert!(selected[1].score.is_none());
        assert!(selected[1].passed.is_none());
        assert!(parse(&input, Some("C")).unwrap().is_empty());
    }

    #[test]
    fn malformed_grades_and_denied_access_are_not_empty_successes() {
        let malformed = json!({"code":200,"data":{"termScoreList":[{"termCode":"A","scoreList":[{"courseName":"示例"}]}]}});
        assert!(matches!(parse(&malformed, None), Err(Error::Schema(_))));
        assert!(matches!(
            parse(&json!({"code":403}), None),
            Err(Error::Authorization(_))
        ));
        assert!(matches!(
            parse(&json!({"code":"500"}), None),
            Err(Error::Business { code: 500, .. })
        ));
        assert!(
            parse(&json!({"code":200,"data":{"termScoreList":[]}}), None)
                .unwrap()
                .is_empty()
        );
    }
}
