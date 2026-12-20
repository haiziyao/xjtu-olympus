use super::*;
pub struct Jwxt<'a>(&'a Services);
impl<'a> Sites<'a> {
    pub fn jwxt(&self) -> Jwxt<'a> {
        Jwxt(self.0)
    }
}
pub struct Grade {
    pub course: String,
    pub code: Option<String>,
    pub term: String,
    pub credits: Option<f64>,
    pub score: Option<String>,
    pub gpa: Option<f64>,
    pub passed: Option<bool>,
}
pub struct Exam {
    pub course: String,
    pub date: String,
    pub time: Option<String>,
    pub location: Option<String>,
    pub seat: Option<String>,
}
#[derive(Default)]
pub struct Summary {
    pub earned_credits: f64,
    pub mean: Option<f64>,
    pub gpa: Option<f64>,
    pub gpa_credits: f64,
    pub graded_credits: f64,
    pub incomplete: usize,
}
impl Summary {
    /// 仅统计可识别的记录，按学分加权。重修记录按教务返回的有效记录处理。
    pub fn calculate(rows: &[Grade]) -> Self {
        let mut out = Self::default();
        let (mut weighted, mut points) = (0., 0.);
        for g in rows {
            let Some(c) = g.credits.filter(|c| *c > 0.) else {
                out.incomplete += 1;
                continue;
            };
            if g.passed == Some(true) {
                out.earned_credits += c
            }
            if let Some(score) = g
                .score
                .as_ref()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| (0.0..=100.0).contains(n))
            {
                out.graded_credits += c;
                weighted += c * score;
            }
            if let Some(gpa) = g.gpa.filter(|x| *x >= 0.) {
                points += c * gpa;
                out.gpa_credits += c;
            }
            if g.passed.is_none() || g.gpa.is_none() {
                out.incomplete += 1
            }
        }
        if out.gpa_credits > 0. {
            out.gpa = Some(points / out.gpa_credits)
        }
        if out.graded_credits > 0. {
            out.mean = Some(weighted / out.graded_credits)
        }
        out
    }
}
const BASE: &str = "https://jwxt.xjtu.edu.cn/jwapp/sys";
impl Jwxt<'_> {
    pub async fn user(&self) -> Result<Value> {
        let mut v = self
            .0
            .client()
            .get(crate::endpoints::JWXT_USER)
            .send_json()
            .await?;
        if !v["datas"].is_object() {
            return Err(Error::Schema("教务身份"));
        }
        let data = &mut v["datas"];
        let number = required(data, "userId")?;
        self.0.ctx.check_student_number(&number)?;
        Ok(
            json!({"userId":number,"userName":text(&data["userName"]),"userType":text(&data["userType"])}),
        )
    }
    async fn table(
        &self,
        path: &str,
        table: &'static str,
        params: &[(&str, &str)],
    ) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for page in 1..=100 {
            let n = page.to_string();
            let mut data = params.to_vec();
            data.extend([("pageSize", "100"), ("pageNumber", &n)]);
            let v = self
                .0
                .client()
                .post(format!("{BASE}/{path}/{table}.do"))
                .header("Referer", format!("{BASE}/homeapp/index.do"))
                .header("X-Requested-With", "XMLHttpRequest")
                .form(&data)
                .send_json()
                .await?;
            if v["code"] != 0 && v["code"] != "0" {
                return Err(Error::Authorization("教务"));
            }
            let t = &v["datas"][table];
            let batch = t["rows"].as_array().ok_or(Error::Schema(table))?;
            if !batch.is_empty() && out.ends_with(batch) {
                return Err(Error::Schema("教务重复分页"));
            }
            out.extend_from_slice(batch);
            let total = text(&t["totalSize"]).and_then(|v| v.parse::<usize>().ok());
            if total.map_or(batch.len() < 100, |size| out.len() >= size) {
                return Ok(out);
            }
            if batch.is_empty() {
                break;
            }
        }
        Err(Error::Schema("教务分页未完成"))
    }
    pub async fn term(&self) -> Result<String> {
        let data = self.table("wdkb/modules/jshkcb", "dqxnxq", &[]).await?;
        required(data.first().ok_or(Error::Schema("当前学期"))?, "DM")
    }
    pub async fn grades(&self, term: Option<&str>) -> Result<Vec<Grade>> {
        let condition =
            |k: &str, v: &str| json!({"name":k,"value":v,"builder":"equal","linkOpt":"AND"});
        let mut filters = vec![condition("SFYX", "1")];
        if let Some(t) = term {
            filters.push(condition("XNXQDM", t))
        }
        let data = self
            .table(
                "cjcx/modules/cjcx",
                "xscjcx",
                &[("querySetting", &json!(filters).to_string())],
            )
            .await?;
        data.iter()
            .map(|r| {
                Ok(Grade {
                    course: required(r, "KCM")?,
                    code: text(&r["KCH"]),
                    term: required(r, "XNXQDM")?,
                    credits: number(&r["XF"]),
                    score: text(&r["ZCJ"]),
                    gpa: number(&r["XFJD"]),
                    passed: match text(&r["SFJG"]).as_deref() {
                        Some("1") => Some(true),
                        Some("0") => Some(false),
                        _ => None,
                    },
                })
            })
            .collect()
    }
    pub async fn exams(&self, term: &str) -> Result<Vec<Exam>> {
        let data = self
            .table(
                "studentWdksapApp/modules/wdksap",
                "wdksap",
                &[("XNXQDM", term), ("*order", "-KSRQ,-KSSJMS")],
            )
            .await?;
        data.iter()
            .map(|r| {
                Ok(Exam {
                    course: required(r, "KCM")?,
                    date: required(r, "KSRQ")?,
                    time: text(&r["KSSJMS"]),
                    location: text(&r["JASMC"]),
                    seat: text(&r["ZWH"]),
                })
            })
            .collect()
    }
    pub async fn evaluations(&self, term: &str) -> Result<Vec<Value>> {
        let mut out = vec![];
        for k in ["01", "05"] {
            let batch = self
                .table(
                    "wspjyyapp/modules/xspj",
                    "cxdwpj",
                    &[
                        ("PGLXDM", k),
                        ("SFPG", "0"),
                        ("SFKF", "1"),
                        ("SFFB", "1"),
                        ("XNXQDM", term),
                    ],
                )
                .await?;
            for row in batch {
                if !out.contains(&row) {
                    out.push(row)
                }
            }
        }
        Ok(out)
    }
    pub async fn rooms(
        &self,
        campus: &str,
        building: &str,
        date: NaiveDate,
        start: u8,
        end: u8,
    ) -> Result<Vec<Value>> {
        if start == 0 || end < start {
            return Err(Error::Input("节次"));
        }
        self.table(
            "kxjas/modules/kxjscx",
            "cxkxjs",
            &[
                ("XXXQDM", campus),
                ("JXLDM", building),
                ("KXRQ", &date.to_string()),
                ("KSJC", &start.to_string()),
                ("JSJC", &end.to_string()),
            ],
        )
        .await
    }
}
impl Academic<'_> {
    pub(crate) fn source(&self) -> Result<Jwxt<'_>> {
        if self.0.graduate {
            return Err(Error::Unsupported("研究生教务"));
        }
        Ok(self.0.site().jwxt())
    }
    pub async fn term(&self) -> Result<String> {
        self.source()?.term().await
    }
    pub async fn grades(&self) -> Result<Vec<Grade>> {
        self.source()?.grades(None).await
    }
    pub async fn exams(&self) -> Result<Vec<Exam>> {
        self.source()?.exams(&self.term().await?).await
    }
    pub async fn summary(&self) -> Result<Summary> {
        Ok(Summary::calculate(&self.grades().await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinct_denominators_for_passed_numeric_and_gpa_credits() {
        let grade = |credits, score: &str, gpa, passed| Grade {
            course: String::new(),
            term: String::new(),
            code: None,
            credits: Some(credits),
            score: Some(score.into()),
            gpa,
            passed: Some(passed),
        };
        let s = Summary::calculate(&[
            grade(3., "90", Some(4.), true),
            grade(1., "50", Some(0.), false),
            grade(2., "通过", None, true),
        ]);
        assert_eq!(s.mean, Some(80.));
        assert_eq!(s.gpa, Some(3.));
        assert_eq!(s.earned_credits, 5.);
        assert_eq!(Summary::calculate(&[]).gpa, None);
    }
}
