use super::*;

#[tokio::test]
async fn provisioning_only_targets_the_single_admin() {
    let db = SqliteStore::open(":memory:").await.unwrap();
    db.execute(|conn| conn.execute_batch("INSERT INTO users(id,username,password_hash) VALUES ('id1','alice','encoded1'),('id2','bob','encoded2');").map_err(database_error)).await.unwrap();
    assert!(db.admin_username().await.is_err());
    db.init_admin("admin-test", "example password")
        .await
        .unwrap();
    assert_eq!(db.admin_username().await.unwrap(), "admin-test");
    assert!(db.execute(|conn| conn.execute_batch("INSERT INTO users(id,username,password_hash,usertype) VALUES ('id3','eve','encoded3','admin');").map_err(database_error)).await.is_err());
    assert!(db.execute(|conn| conn.execute_batch("INSERT INTO users(id,username,password_hash,usertype) VALUES ('id4','mallory','encoded4','unknown');").map_err(database_error)).await.is_err());
    let digest = "ee".repeat(32);
    assert!(db
        .auth_create_session("id1", "encoded1", &digest, 4_000_000_000)
        .await
        .unwrap());
    assert!(db.reset_admin("alice", "example password").await.is_err());
    db.reset_admin("admin-test", "new example password")
        .await
        .unwrap();
    assert_eq!(
        db.auth_credentials("alice").await.unwrap(),
        Some(("id1".into(), "encoded1".into()))
    );
    assert_eq!(
        db.auth_session_actor(&digest, 1).await.unwrap(),
        Some(("id1".into(), "alice".into()))
    );
}

#[tokio::test]
async fn credential_lifecycle_preserves_identity_and_rejects_stale_login() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.sqlite3");
    let db = SqliteStore::open(&path).await.unwrap();
    let first = "first example password";
    let digest = "ab".repeat(32);
    assert!(db.auth_credentials("admin").await.unwrap().is_none());
    assert!(db.init_admin("admin", "short").await.is_err());
    assert!(db.reset_admin("admin", first).await.is_err());
    db.init_admin("admin", first).await.unwrap();
    assert!(db.init_admin("other", first).await.is_err());
    let (id, old_hash) = db.auth_credentials("admin").await.unwrap().unwrap();
    assert_ne!(old_hash, first);
    let expires = 4_000_000_000;
    assert!(db
        .auth_create_session(&id, &old_hash, &digest, expires)
        .await
        .unwrap());
    let db2 = SqliteStore::open(&path).await.unwrap();
    assert_eq!(
        db2.auth_session_actor(&digest, expires - 1).await.unwrap(),
        Some((id.clone(), "admin".into()))
    );
    assert!(db2
        .auth_session_actor(&digest, expires)
        .await
        .unwrap()
        .is_none());
    db2.reset_admin("admin", first).await.unwrap(); // same plaintext, fresh salt
    let (same_id, new_hash) = db.auth_credentials("admin").await.unwrap().unwrap();
    assert_eq!(same_id, id);
    assert_ne!(old_hash, new_hash);
    assert!(db
        .auth_session_actor(&digest, expires - 1)
        .await
        .unwrap()
        .is_none());
    assert!(!db
        .auth_create_session(&id, &old_hash, &digest, expires)
        .await
        .unwrap());
    assert!(db
        .auth_create_session(&id, &new_hash, &digest, expires)
        .await
        .unwrap());
    db.auth_revoke_session(&digest).await.unwrap();
    assert!(db
        .auth_session_actor(&digest, expires - 1)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn simultaneous_setup_creates_exactly_one_admin() {
    let db = SqliteStore::open(":memory:").await.unwrap();
    let (left, right) = tokio::join!(
        db.init_admin("alice", "example password"),
        db.init_admin("bob", "example password")
    );
    assert_ne!(left.is_ok(), right.is_ok());
}
