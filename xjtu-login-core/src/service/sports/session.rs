//! 体测 H5 用 CAS 回调片段里的字段换取 PHP 会话。字段仅存在于同代内存缓存。
use super::*;
use crate::{AccessMode, AccessPolicy, RequestBuilder, Requester, SsoGrant, SsoSite};
use aes::{
    Aes128,
    cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray},
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use md5::{Digest, Md5};
use std::{collections::BTreeMap, time::SystemTime};
use url::{Url, form_urlencoded};

const ORIGIN: &str = "https://tyxylp.xjtu.edu.cn";
const APP: &str = "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/view/h5xajt/#/pages/index/index";
const CHECK: &str =
    "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/public/index.php/index/Index/checkLogin";
const REFERER: &str =
    "https://tyxylp.xjtu.edu.cn/bdlp_h5_fitness_test/view/fitness/homepage/year_fitness.html";
const V3_SIGN_SALT: &str = "rDJiNB9j7vD2";
const V3_AES_KEY: &[u8; 16] = b"Wet2C8d34f62ndi3";
const V3_AES_IV: &[u8; 16] = b"K6iv85jBD8jgf32D";
const REQUIRED: [&str; 7] = [
    "uid",
    "school_id",
    "student_num",
    "user_type",
    "card_id",
    "token",
    "term_id",
];
type Fields = BTreeMap<String, String>;

fn launch(url: &Url) -> Result<Fields> {
    let bad = Error::Authorization("体育回调");
    if !SsoSite::Sports.accepts(url) || url.path() != "/bdlp_h5_fitness_test/view/h5xajt/" {
        return Err(bad);
    }
    let query = url
        .fragment()
        .and_then(|f| f.strip_prefix("/pages/index/index?"))
        .ok_or_else(|| bad.clone())?;
    let mut values = Fields::new();
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        if key != "login_type" && !REQUIRED.contains(&key.as_ref()) {
            continue;
        }
        if values
            .insert(key.into_owned(), value.trim().into())
            .is_some()
        {
            return Err(bad);
        }
    }
    if REQUIRED
        .iter()
        .any(|k| values.get(*k).is_none_or(String::is_empty))
    {
        return Err(bad);
    }
    if values.get("login_type").is_none_or(String::is_empty) {
        values.insert("login_type".into(), "4".into());
    }
    Ok(values)
}

// 仅复用平台公开 H5 协议中的校验格式，摘要不用于本地凭据保护。
fn exchange_form(fields: &Fields, timestamp: u64, nonce: u32) -> Fields {
    let mut form = fields.clone();
    form.remove("term_id");
    form.insert("timestamp".into(), timestamp.to_string());
    form.insert("nonce".into(), format!("{nonce:06}"));
    form.insert("course_id".into(), "0".into());
    form.insert("type".into(), "1".into());
    let mut digest = Md5::new();
    for (key, value) in &form {
        digest.update(key);
        digest.update(value);
    }
    digest.update("rDJiNB9j7vD2");
    form.insert("sign".into(), hex::encode(digest.finalize()));
    form.insert("term_id".into(), String::new());
    form.insert("id".into(), String::new());
    form
}

fn post(client: &Requester, url: &str, referer: &str, fields: &Fields) -> RequestBuilder {
    client
        .post(url)
        .header("Origin", ORIGIN)
        .header("Referer", referer)
        .header("X-Requested-With", "XMLHttpRequest")
        .form(fields)
}
fn status(value: &Value) -> Option<i64> {
    let status = &value["status"];
    status
        .as_i64()
        .or_else(|| status.as_str()?.trim().parse().ok())
}
pub(in crate::service) fn expired(value: &Value) -> bool {
    status(value) == Some(-1)
        || (status(value) != Some(1)
            && value["info"]
                .as_str()
                .is_some_and(|s| s.contains("登录信息失效") || s.contains("请重新登录")))
}

pub(in crate::service) async fn exchange(svc: &Services, grant: SsoGrant) -> Result<String> {
    if grant.mode != AccessMode::Direct {
        return Err(Error::UnsupportedRoute);
    }
    let fields = launch(&grant.callback)?;
    svc.ctx.check_student_number(&fields["student_num"])?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| Error::Input("系统时间"))?;
    let form = exchange_form(&fields, now.as_secs(), rand::random::<u32>() % 1_000_000);
    let result = post(&grant.requester, CHECK, REFERER, &form)
        .send_json()
        .await?;
    if status(&result) != Some(1) {
        return Err(Error::Authorization("体育会话"));
    }
    serde_urlencoded::to_string(fields).map_err(|_| Error::Schema("体育回调"))
}

fn business_fields(cache: &str, id: u8, args: &[(&str, &str)]) -> Fields {
    // 输入仅来自本模块 exchange。覆盖默认字段，避免同名表单项被服务器按不同顺序解析。
    let mut fields: Fields = form_urlencoded::parse(cache.as_bytes())
        .into_owned()
        .collect();
    let visitor = if id == 98 {
        fields["uid"].clone()
    } else {
        String::new()
    };
    fields.insert("visit_uid".into(), visitor);
    fields.insert("class_id".into(), "0".into());
    fields.insert("course_id".into(), "0".into());
    fields.insert("type".into(), "1".into());
    for &(k, v) in args {
        fields.insert(k.into(), v.into());
    }
    fields
}

// 少数响应保留平台业务字段。授权材料不应随这些字段交给调用者。
fn strip_credentials(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| {
                ![
                    "token",
                    "access_token",
                    "cookie",
                    "authorization",
                    "sign",
                    "ticket",
                ]
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
            });
            for v in map.values_mut() {
                strip_credentials(v);
            }
        }
        Value::Array(rows) => rows.iter_mut().for_each(strip_credentials),
        _ => {}
    }
}

fn decode(ctx: &crate::AccountContext, id: u8, mut result: Value) -> Result<Value> {
    if expired(&result) {
        return Err(Error::Authorization("体育会话"));
    }
    strip_credentials(&mut result);
    // 计划与场次返回的是对象或数组，没有统一的 status/data。
    if matches!(id, 73..=76 | 82) {
        return Ok(result);
    }
    match status(&result) {
        Some(1) => (),
        Some(code) => {
            return Err(Error::Business {
                operation: "体育查询",
                code,
            });
        }
        None => return Err(Error::Schema("体育业务状态")),
    }
    let data = result.get_mut("data").ok_or(Error::Schema("体育响应"))?;
    if matches!(id, 69 | 84)
        || data
            .get("student_num")
            .is_some_and(|v| !v.is_null() && v != "")
    {
        ctx.check_student_number(&required(data, "student_num")?)?;
    }
    if matches!(id, 80 | 86) {
        // 免测类型和预约资格说明在 data 之外。只挑选所需字段。
        return Ok(if id == 80 {
            if result.get("freeType").is_none() {
                return Err(Error::Schema("免测类型"));
            }
            json!({"year":result["data"],"free_types":result["freeType"],"miance":result["miance"],"hide_bmi":result["hideBmi"]})
        } else {
            json!({"restrictions":result["data"],"info":result["info"]})
        });
    }
    Ok(data.take())
}

pub(super) async fn read(svc: &Services, id: u8, args: &[(&str, &str)]) -> Result<Value> {
    if svc.policy == AccessPolicy::WebVpn {
        return Err(Error::UnsupportedRoute);
    }
    let url = registry::read_url(id, registry::Auth::Sports)?;
    let token = svc.site_token(SsoSite::Sports).await?;
    let response = token
        .read(|client, cache| post(client, url, APP, &business_fields(cache, id, args)))
        .await?;
    decode(&svc.ctx, id, response)
}

fn aes128_cbc_pkcs7_encrypt(plain: &[u8]) -> String {
    let cipher = Aes128::new(GenericArray::from_slice(V3_AES_KEY));
    let pad = 16 - (plain.len() % 16);
    let mut buf = Vec::with_capacity(plain.len() + pad);
    buf.extend_from_slice(plain);
    buf.resize(plain.len() + pad, pad as u8);
    let mut prev = *V3_AES_IV;
    for chunk in buf.chunks_exact_mut(16) {
        for i in 0..16 {
            chunk[i] ^= prev[i];
        }
        let block = GenericArray::from_mut_slice(chunk);
        cipher.encrypt_block(block);
        prev.copy_from_slice(chunk);
    }
    BASE64.encode(buf)
}

fn aes128_cbc_pkcs7_decrypt(b64: &str) -> Result<Vec<u8>> {
    let clean: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    let mut buf = BASE64
        .decode(clean.as_bytes())
        .map_err(|_| Error::Schema("体育响应解密"))?;
    if buf.is_empty() || buf.len() % 16 != 0 {
        return Err(Error::Schema("体育响应长度"));
    }
    let cipher = Aes128::new(GenericArray::from_slice(V3_AES_KEY));
    let mut prev = *V3_AES_IV;
    for chunk in buf.chunks_exact_mut(16) {
        let mut ct = [0u8; 16];
        ct.copy_from_slice(chunk);
        let block = GenericArray::from_mut_slice(chunk);
        cipher.decrypt_block(block);
        for i in 0..16 {
            chunk[i] ^= prev[i];
        }
        prev = ct;
    }
    let pad = *buf.last().ok_or(Error::Schema("体育响应填充"))? as usize;
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err(Error::Schema("体育响应填充"));
    }
    if buf[buf.len() - pad..].iter().any(|&b| b as usize != pad) {
        return Err(Error::Schema("体育响应填充"));
    }
    buf.truncate(buf.len() - pad);
    Ok(buf)
}

fn v3_sign(fields: &BTreeMap<String, Value>) -> String {
    let mut digest = Md5::new();
    for (k, v) in fields {
        digest.update(k.as_bytes());
        match v {
            Value::String(s) => digest.update(s.as_bytes()),
            Value::Number(n) => digest.update(n.to_string().as_bytes()),
            Value::Bool(b) => digest.update(if *b { "true" } else { "false" }.as_bytes()),
            Value::Null => {}
            other => digest.update(other.to_string().as_bytes()),
        }
    }
    digest.update(V3_SIGN_SALT.as_bytes());
    hex::encode(digest.finalize())
}

fn v3_payload(cache: &str, args: &[(&str, &str)], timestamp: u64, nonce: u32) -> Result<String> {
    let mut map = BTreeMap::new();
    for (k, v) in form_urlencoded::parse(cache.as_bytes()) {
        if !v.is_empty() || k != "uid" {
            map.insert(k.into_owned(), Value::String(v.into_owned()));
        }
    }
    map.insert("timestamp".into(), json!(timestamp));
    map.insert("version".into(), json!(1));
    map.insert("nonce".into(), Value::String(format!("{nonce:06}")));
    map.insert("ostype".into(), json!(5));
    map.insert("class_id".into(), json!(0));
    map.insert("course_id".into(), json!(0));
    for &(k, v) in args {
        if let Ok(n) = v.parse::<i64>() {
            map.insert(k.into(), json!(n));
        } else {
            map.insert(k.into(), Value::String(v.into()));
        }
    }
    let sign = v3_sign(&map);
    map.insert("sign".into(), Value::String(sign));
    let json_bytes = serde_json::to_vec(&map).map_err(|_| Error::Schema("体育请求编码"))?;
    Ok(aes128_cbc_pkcs7_encrypt(&json_bytes))
}

fn decode_v3_body(raw_text: &str) -> Result<Value> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Err(Error::Schema("体育响应为空"));
    }
    let mut value: Value = if trimmed.starts_with('{') || trimmed.starts_with('[') {
        serde_json::from_str(trimmed).map_err(|_| Error::Schema("体育响应解析"))?
    } else {
        let plain = aes128_cbc_pkcs7_decrypt(trimmed.trim_matches('"'))?;
        serde_json::from_slice(&plain).map_err(|_| Error::Schema("体育响应解析"))?
    };
    if let Some(code) = status(&value) {
        if matches!(code, -1 | 101 | 102 | 103) {
            return Err(Error::Authorization("体育会话"));
        }
        if code != 1 {
            return Err(Error::Business {
                operation: "体育查询",
                code,
            });
        }
        if let Some(Value::String(enc)) = value.get("data") {
            let trimmed_enc = enc.trim();
            if !trimmed_enc.is_empty() {
                let decrypted = aes128_cbc_pkcs7_decrypt(trimmed_enc)?;
                let parsed: Value =
                    serde_json::from_slice(&decrypted).map_err(|_| Error::Schema("体育响应数据"))?;
                value["data"] = parsed;
            } else {
                value["data"] = Value::Null;
            }
        }
    }
    strip_credentials(&mut value);
    Ok(value)
}

pub(super) async fn read_v3(svc: &Services, id: u8, args: &[(&str, &str)]) -> Result<Value> {
    if svc.policy == AccessPolicy::WebVpn {
        return Err(Error::UnsupportedRoute);
    }
    let url = registry::read_url(id, registry::Auth::Sports)?;
    let token = svc.site_token(SsoSite::Sports).await?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| Error::Input("系统时间"))?
        .as_secs();
    let nonce = rand::random::<u32>() % 1_000_000;
    let raw = token
        .read_text(|client, cache| {
            let mut form = Fields::new();
            form.insert("ostype".into(), "5".into());
            let enc = v3_payload(cache, args, now, nonce).unwrap_or_default();
            form.insert("data".into(), enc);
            post(client, url, APP, &form)
        })
        .await?;
    decode_v3_body(&raw)
}

pub(super) async fn write(
    svc: &Services,
    id: u8,
    args: &[(&str, &str)],
    check_draft: impl Fn() -> Result<()>,
) -> Result<Value> {
    if svc.policy == AccessPolicy::WebVpn {
        return Err(Error::UnsupportedRoute);
    }
    if !matches!(id, 78 | 79 | 81 | 89 | 94 | 99) {
        return Err(Error::Unsupported("未开放的体育操作"));
    }
    check_draft()?;
    let token = svc.site_token(SsoSite::Sports).await?;
    // 首次登录或重新认证可能耗时超过草稿有效期。
    check_draft()?;
    let result = token
        .write_once(id, |client, cache| {
            post(
                client,
                registry::url(id),
                APP,
                &business_fields(cache, id, args),
            )
        })
        .await?;
    write_result(result)
}

fn write_result(mut result: Value) -> Result<Value> {
    match status(&result) {
        Some(1) => {
            strip_credentials(&mut result);
            Ok(result
                .get_mut("data")
                .map(Value::take)
                .unwrap_or(Value::Null))
        }
        Some(code) => Err(Error::Business {
            operation: "体育操作",
            code,
        }),
        // 包括免跑申请在内，缺少状态不能认定成功。
        None => Err(Error::OutcomeUnknown("体育操作")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writes_require_explicit_success_and_omit_credentials() {
        for value in [
            json!({}),
            json!({"data":true}),
            json!({"status":"ok"}),
            Value::Null,
        ] {
            assert!(matches!(write_result(value), Err(Error::OutcomeUnknown(_))));
        }
        assert!(matches!(
            write_result(json!({"status":"-1"})),
            Err(Error::Business { code: -1, .. })
        ));
        assert_eq!(
            write_result(json!({"status":"1","data":{"id":"7","token":"test"}})).unwrap(),
            json!({"id":"7"})
        );
        assert_eq!(write_result(json!({"status":1})).unwrap(), Value::Null);
    }
    #[test]
    fn callback_is_bound_to_a_single_expected_target_and_identity() {
        let input = format!(
            "{APP}?uid=7&token=test%2Bonly&user_type=2&school_id=s&term_id=t&student_num=demo&card_id=3&unused=extra"
        );
        for bad in [
            input.replace("https:", "http:"),
            input.replace("tyxylp.", "other."),
            input.replace("h5xajt", "another"),
            input.replace("uid=7", "uid="),
            format!("{input}&student_num=other"),
            input.replace("edu.cn/", "edu.cn:999/"),
        ] {
            assert!(launch(&Url::parse(&bad).unwrap()).is_err())
        }
        let fields = launch(&Url::parse(&input).unwrap()).unwrap();
        assert_eq!(fields.len(), 8);
        assert_eq!(fields["token"], "test+only");
        let form = exchange_form(&fields, 123, 15);
        assert_eq!(form["nonce"], "000015");
        assert_eq!(form["term_id"], "");
        assert_eq!(form["sign"].len(), 32);
        let cache = serde_urlencoded::to_string(fields).unwrap();
        let records = business_fields(&cache, 98, &[("term_id", "new")]);
        assert_eq!(records["term_id"], "new");
        assert_eq!(records["visit_uid"], "7");
        assert_eq!(records["token"], "test+only");
        assert!(!records.contains_key("sign"));
        assert_eq!(
            business_fields(&cache, 71, &[("student_num", "")])["student_num"],
            ""
        );
    }
    #[test]
    fn separate_expiration_from_absent_or_foreign_data() {
        let ctx =
            crate::AccountContext::builder(crate::Account::new("demo", "test".into()).unwrap())
                .expected_student_number("expected")
                .build()
                .unwrap();
        assert!(expired(&json!({"status":"-1"})));
        assert!(expired(&json!({"status":0,"info":"请重新登录"})));
        assert!(!expired(&json!({"status":0,"info":"拒绝访问"})));
        assert!(
            decode(&ctx, 84, json!({"status":1,"data":{"student_num":"other"}}))
                .unwrap_err()
                .identity_conflict()
        );
        assert!(decode(&ctx, 69, json!({"status":1,"data":{}})).is_err());
        assert!(decode(&ctx, 68, json!({"status":0,"data":[]})).is_err());
        let qualification =
            decode(&ctx, 86, json!({"status":"1","data":[],"info":"说明"})).unwrap();
        assert_eq!(qualification["info"], "说明");
        let student = decode(&ctx,84,json!({"status":"1","data":{"student_num":"expected","token":"example","nested":[{"Authorization":"test"}]}})).unwrap();
        assert_eq!(student, json!({"student_num":"expected","nested":[{}]}));
    }

    #[test]
    fn v3_aes_roundtrip_and_signing() {
        let sample = br#"{"course_id":123,"name":"table tennis","ok":true}"#;
        let enc = aes128_cbc_pkcs7_encrypt(sample);
        assert_ne!(enc, String::from_utf8_lossy(sample));
        let dec = aes128_cbc_pkcs7_decrypt(&enc).unwrap();
        assert_eq!(dec, sample);

        let mut fields = BTreeMap::new();
        fields.insert("a".into(), json!(1));
        fields.insert("b".into(), json!("hi"));
        let expected_sig = {
            let mut d = Md5::new();
            d.update(b"a1bhirDJiNB9j7vD2");
            hex::encode(d.finalize())
        };
        assert_eq!(v3_sign(&fields), expected_sig);

        let payload_b64 = v3_payload("uid=7&student_num=12345&token=abc", &[("course_id", "649")], 1000, 42).unwrap();
        let plain = aes128_cbc_pkcs7_decrypt(&payload_b64).unwrap();
        let parsed: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(parsed["course_id"], json!(649));
        assert_eq!(parsed["nonce"], json!("000042"));
        assert_eq!(parsed["sign"].as_str().unwrap().len(), 32);

        let wrapped = json!({"status": 1, "data": enc}).to_string();
        let decoded = decode_v3_body(&wrapped).unwrap();
        assert_eq!(decoded["data"]["course_id"], json!(123));
        assert!(matches!(
            decode_v3_body(r#"{"status":102,"info":"expired"}"#),
            Err(Error::Authorization("体育会话"))
        ));
    }
}
