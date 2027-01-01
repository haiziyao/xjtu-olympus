use super::*;
use std::collections::HashSet;

fn concrete(id: u8) -> Url {
    let url = url(id)
        .replace("{id}", "1")
        .replace("{owner}", "students/2")
        .replace("{action}", "cancel")
        .replace("{activity}", "3")
        .replace("{upload_id}", "4")
        .replace("{replay}", "abc-01_A");
    Url::parse(&url).unwrap()
}

#[test]
fn stable_ids_unique_targets_and_routes() {
    let mut unique = HashSet::new();
    let mut routes = [0; 4];
    for id in 1..=114 {
        let op = operation(id);
        assert_eq!(id, op.id);
        assert!(unique.insert((&op.method, op.url)));
        let target = concrete(id);
        assert!(!target.as_str().contains("%7B"));
        assert_eq!(target.query(), None);
        match op.route {
            Route::Direct => {
                routes[0] += 1;
                if target.scheme() != "https" {
                    assert_eq!(op.auth, Auth::Anonymous);
                    assert!(matches!(id, 63..=65));
                }
            }
            Route::Adaptive => {
                routes[1] += 1;
                assert!(matches!(id, 24..=43));
                assert_eq!(target.scheme(), "https");
                assert_eq!(
                    op.auth,
                    if id <= 33 {
                        Auth::Undergraduate
                    } else {
                        Auth::Postgraduate
                    }
                );
            }
            Route::WebVpn => {
                routes[2] += 1;
                assert_eq!(
                    op.auth,
                    match id {
                        4 => Auth::Hello,
                        61 | 62 | 103..=105 => Auth::Library,
                        66 | 67 | 100 => Auth::Venue,
                        _ => panic!("unexpected VPN operation"),
                    }
                );
            }
            Route::Blocked => {
                routes[3] += 1;
                assert_eq!(id, 90);
            }
        }
    }
    assert_eq!(routes, [84, 20, 9, 1]);
}

#[test]
fn only_public_operations_use_the_anonymous_client() {
    let public: Vec<_> = (0..=255u8)
        .filter(|id| anonymous_url(*id).is_ok())
        .collect();
    assert_eq!(
        public,
        [
            54, 55, 56, 57, 58, 59, 60, 63, 64, 65, 95, 101, 112, 113, 114
        ]
    );
    for id in public {
        let op = operation(id);
        assert_eq!(op.auth, Auth::Anonymous);
        assert_eq!(op.method, Method::GET);
        assert_eq!(op.effect, Effect::Read);
        assert_eq!(op.route, Route::Direct);
        assert!(!op.allows_refresh());
    }
}

#[test]
fn effects_and_access_are_independent_of_http_method() {
    let writes: Vec<_> = (1..=114)
        .filter(|id| operation(*id).effect == Effect::Write)
        .collect();
    assert_eq!(
        writes,
        [
            12, 31, 32, 33, 41, 42, 43, 67, 78, 79, 81, 89, 90, 94, 99, 100, 103, 104, 105, 110,
            111
        ]
    );
    for id in writes {
        let op = operation(id);
        assert!(read_url(id, op.auth).is_err());
        assert!(!op.allows_refresh());
    }
    assert_eq!(operation(19).method, Method::POST);
    assert!(operation(19).allows_refresh());
    assert_eq!(operation(104).method, Method::GET);
    for id in [12, 56, 66, 67, 88, 90, 100, 106, 108, 109] {
        assert!(!operation(id).allows_refresh());
    }
}

#[test]
fn every_target_rejects_wrong_auth_method_and_destination() {
    for id in 1..=114 {
        let op = operation(id);
        let mut dest = concrete(id);
        let enabled = id != 90;
        assert_eq!(op.permits(op.auth, &op.method, &dest), enabled, "OP-{id}");
        assert_eq!(
            read_url(id, op.auth).is_ok(),
            enabled && op.effect == Effect::Read
        );
        dest.set_query(Some("page=1"));
        assert_eq!(op.permits(op.auth, &op.method, &dest), enabled);
        for other in &OPERATIONS {
            if op.auth != other.auth {
                assert!(!op.permits(other.auth, &op.method, &dest));
            }
        }
        assert!(!op.permits(op.auth, &Method::DELETE, &dest));
        dest.set_fragment(Some("f"));
        assert!(!op.permits(op.auth, &op.method, &dest));
        dest.set_fragment(None);
        dest.set_host(Some("example.org")).unwrap();
        assert!(!op.permits(op.auth, &op.method, &dest));
    }
}

#[test]
fn parameter_segments_are_constrained() {
    let valid = |id, path: &str| {
        let op = operation(id);
        let mut dest = concrete(id);
        dest.set_path(path);
        op.permits(op.auth, &op.method, &dest)
    };
    assert!(valid(50, "/api/activities/1/groups/2/submission_list"));
    for owner in [
        "groups",
        "groups/0",
        "students/1/2",
        "students/%2f",
        "users/1",
    ] {
        assert!(!valid(
            50,
            &format!("/api/activities/1/{owner}/submission_list")
        ));
    }
    assert!(!valid(33, "/sa/student/leaves/2/delete"));
    assert!(!valid(48, "/api/activities/1/"));
    assert!(!valid(
        109,
        &format!("/api/embed/lesson-activities/captures/{}", "x".repeat(201))
    ));
}

#[test]
fn checked_read_never_authorizes_cross_site_or_write_requests() {
    for op in &OPERATIONS {
        let target = concrete(op.id);
        let result = checked_read(op.auth, &op.method, &target);
        assert_eq!(result.is_ok(), read_url(op.id, op.auth).is_ok());
        if let Ok(matched) = result {
            assert_eq!(op.id, matched.id);
        }
        assert!(checked_read(op.auth, &Method::DELETE, &target).is_err());
    }
    assert!(checked_read(Auth::Portal, &Method::GET, &concrete(4)).is_err());
    assert!(checked_read(Auth::Library, &Method::GET, &concrete(104)).is_err());
    let mut dest = concrete(1);
    dest.set_path("/unknown");
    assert!(checked_read(Auth::Portal, &Method::GET, &dest).is_err());
}
