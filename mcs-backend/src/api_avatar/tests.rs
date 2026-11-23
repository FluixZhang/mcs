use super::*;
use serde_json::json;
use std::{fs, os::unix::fs::symlink, time::SystemTime};
const ID: &str = "abcdef0123456789abcdef0123456789";
#[test]
fn live_membership_uses_uuid_only() {
    let formatted = "ABCDEF01-2345-6789-ABCD-EF0123456789";
    assert_eq!(uuid(formatted).as_deref(), Some(ID));
    for s in [
        "",
        "../",
        "abcdef0123456789abc-ef0123456789",
        "urn:uuid:abcdef0123456789abcdef0123456789",
    ] {
        assert_eq!(uuid(s), None)
    }
    let mut s = TelemetrySnapshot {
        data: json!({"players":[{"name":ID},{"uuid":formatted}]}),
        stale: false,
        received_at: Instant::now(),
        transport_received_at: Instant::now(),
    };
    assert!(permitted(Some(&s), ID));
    s.stale = true;
    assert!(!permitted(Some(&s), ID));
    s.stale = false;
    s.data = json!({"players":[{"name":ID}]});
    assert!(!permitted(Some(&s), ID));
    assert!(!permitted(None, ID));
}
#[test]
fn hit_expiry_collision_and_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = cache::open(tmp.path()).unwrap();
    let slot = cache::slot(ID);
    let path = tmp.path().join(format!(".mcs/avatars/{slot:02x}"));
    for (v, secs) in [
        (Err(Failure::Missing), 300),
        (Err(Failure::Unavailable), 300),
        (Ok([101; PIXELS]), 86400),
    ] {
        cache::save(&dir, slot, ID, &v).unwrap();
        assert_eq!(cache::load(&dir, slot, ID).unwrap(), Some(v));
        assert_eq!(cache::load(&dir, slot, &"f".repeat(32)).unwrap(), None);
        fs::File::open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
        assert_eq!(cache::load(&dir, slot, ID).unwrap(), None);
    }
    fs::write(path, ID).unwrap();
    assert_eq!(cache::load(&dir, slot, ID).unwrap(), None);
}
#[test]
fn cache_does_not_follow_links() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mcs = tmp.path().join(".mcs");
    symlink(outside.path(), &mcs).unwrap();
    assert!(cache::open(tmp.path()).is_err());
    fs::remove_file(&mcs).unwrap();
    let dir = cache::open(tmp.path()).unwrap();
    let file = mcs.join("avatars/00");
    let target = outside.path().join("target");
    fs::write(&target, "untouched").unwrap();
    symlink(&target, &file).unwrap();
    assert!(cache::load(&dir, 0, ID).is_err());
    fs::remove_file(&file).unwrap();
    fs::hard_link(&target, &file).unwrap();
    assert!(cache::load(&dir, 0, ID).is_err());
    cache::save(&dir, 0, ID, &Err(Failure::Missing)).unwrap();
    assert_eq!(fs::read(target).unwrap(), b"untouched");
}
#[test]
fn upstream_budget_is_bounded_across_requests_and_recovers() {
    let limits = limits();
    let now = Instant::now();
    for _ in 0..60 {
        assert!(limits.admit(now));
    }
    assert!(!limits.admit(now + Duration::from_secs(59)));
    assert!(limits.admit(now + Duration::from_secs(60)));
}
#[tokio::test]
async fn concurrent_misses_share_one_fetch_and_return_local_png() {
    let root = tempfile::tempdir().unwrap();
    let limits = limits();
    let count = std::sync::atomic::AtomicUsize::new(0);
    let request = || {
        cached(&limits, root.path().to_owned(), ID, async {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::task::yield_now().await;
            Ok([128; PIXELS])
        })
    };
    let (first, second) = tokio::join!(request(), request());
    assert_eq!(count.into_inner(), 1);
    assert_eq!(first, second);
    let response = response(first.unwrap());
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
}
