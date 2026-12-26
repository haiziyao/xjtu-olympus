use super::*;
use crate::{Account, AccountContext, Method};
use url::Url;

fn context() -> AccountContext {
    AccountContext::new(Account::new("student", "example".to_owned()).unwrap()).unwrap()
}

#[tokio::test]
async fn validation_precedes_authentication() {
    let ctx = context();
    let svc = ctx.services();
    let drive = svc.extension().drive();
    for q in [
        drive.list().page(0),
        drive.list().page_size(0),
        drive.list().page_size(101),
        drive.list().keyword("词".repeat(101)),
        drive.list().keyword("a\nb"),
    ] {
        assert!(matches!(q.await, Err(Error::Input(_))));
    }
    assert_eq!(
        ctx.auth_state(crate::AccessMode::Direct, crate::Service::Lms),
        crate::AuthState::Uninitialized
    );
}

#[test]
fn terms_are_encoded_as_json_and_cannot_modify_the_target() {
    let svc = context().services();
    let term = "开题&parentId=88#\"";
    let req = svc
        .extension()
        .drive()
        .list()
        .keyword(term)
        .folder(42)
        .request()
        .unwrap();
    let (method, url) = req.logical_target().unwrap();
    assert_eq!(method, Method::GET);
    assert_eq!(url.query_pairs().count(), 3);
    let fields = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(fields["page"], "1");
    assert_eq!(fields["page_size"], "50");
    let condition: Value = serde_json::from_str(&fields["conditions"]).unwrap();
    assert_eq!(condition["keyword"], term);
    assert_eq!(condition["parentId"], 42);
    assert!(registry::check_drive_resources(&Method::POST, url).is_err());
    for bad in [
        "http://lms.xjtu.edu.cn/api/user/resources",
        "https://user@lms.xjtu.edu.cn/api/user/resources",
        "https://lms.xjtu.edu.cn/api/user/resources#fragment",
        "https://lms.xjtu.edu.cn/api/uploads",
        "https://example.org/api/user/resources",
    ] {
        assert!(registry::check_drive_resources(method, &Url::parse(bad).unwrap()).is_err());
    }
}

#[test]
fn metadata_projection_preserves_unknown_sizes_and_omits_links() {
    let page = parse_page(
        &json!({"total":"3","resources":[
            {"id":1,"name":"资料","is_folder":true},
            {"id":"2","name":"讲义","size":"0","parent_id":0,"url":"private-link"}
        ]}),
        1,
        2,
    )
    .unwrap();
    assert_eq!(page.total, Some(3));
    assert_eq!(page.items[0].size, None);
    assert!(page.items[0].is_folder);
    assert_eq!(page.items[1].size, Some(0));
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains("private-link")
    );
}

#[test]
fn malformed_or_rejected_data_is_not_an_empty_folder() {
    for invalid in [
        json!({}),
        json!({"success":false,"resources":[]}),
        json!({"resources":[{"id":0,"name":"missing"}]}),
        json!({"resources":[{"id":1,"name":"file","size":-1}]}),
    ] {
        assert!(parse_page(&invalid, 1, 50).is_err());
    }
    let empty = parse_page(&json!({"data":{"resources":[]}}), 1, 50).unwrap();
    assert_eq!(empty.total, None);
    assert!(empty.items.is_empty());
}
