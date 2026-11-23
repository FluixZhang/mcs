//! Local administrator identity and revocable sessions. Never persist a bearer token.
#[cfg(test)]
mod tests;

use super::{database_error, unavailable, SqliteStore, StoreError};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(
        "CREATE TABLE users (
            id TEXT PRIMARY KEY NOT NULL,
            username TEXT NOT NULL UNIQUE,
            password_hash TEXT NOT NULL,
            usertype TEXT NOT NULL DEFAULT 'normal' CHECK(usertype IN ('admin', 'normal')),
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
         );
         CREATE UNIQUE INDEX users_one_admin ON users(usertype) WHERE usertype='admin';
         CREATE TABLE login_sessions (
            token_digest TEXT PRIMARY KEY NOT NULL CHECK(length(token_digest)=64 AND token_digest NOT GLOB '*[^0-9a-f]*'),
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            expires_at INTEGER NOT NULL
         );
         CREATE INDEX login_sessions_expiry ON login_sessions(expires_at);
         CREATE INDEX login_sessions_user ON login_sessions(user_id);",
    ).map_err(database_error)
}

impl SqliteStore {
    /// Exactly one admin can be provisioned; this name is immutable across resets.
    pub async fn admin_username(&self) -> Result<String, StoreError> {
        self.execute(move |db| {
            db.query_row("SELECT username FROM users WHERE usertype='admin'", [], |r| r.get(0))
                .optional()
                .map_err(database_error)?
                .ok_or_else(|| {
                    StoreError::NotFound("administrator not initialized; use --init-admin".into())
                })
        })
        .await
    }

    pub async fn init_admin(&self, username: &str, password: &str) -> Result<(), StoreError> {
        self.set_admin(username, password, false).await
    }

    pub async fn reset_admin(&self, username: &str, password: &str) -> Result<(), StoreError> {
        self.set_admin(username, password, true).await
    }

    async fn set_admin(
        &self,
        username: &str,
        password: &str,
        reset: bool,
    ) -> Result<(), StoreError> {
        if username.is_empty()
            || username.len() > 64
            || !username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(StoreError::Conflict(
                "username must be 1–64 ASCII letters, digits, dots, hyphens or underscores".into(),
            ));
        }
        if !(12..=1024).contains(&password.len()) || password.trim().is_empty() {
            return Err(StoreError::Conflict(
                "password must be 12–1024 bytes and not blank".into(),
            ));
        }
        let username = username.to_owned();
        let password = password.to_owned();
        let encoded = tokio::task::spawn_blocking(move || crate::auth::hash_password(&password))
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
        self.execute(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            if reset {
                let changed = tx.execute("UPDATE users SET password_hash=?1,updated_at=unixepoch() WHERE username=?2 AND usertype='admin'", params![encoded, username]).map_err(database_error)?;
                if changed == 0 { return Err(StoreError::NotFound("administrator does not exist".into())); }
                tx.execute("DELETE FROM login_sessions WHERE user_id=(SELECT id FROM users WHERE username=?1 AND usertype='admin')", [username]).map_err(database_error)?;
            } else {
                let changed = tx.execute("INSERT INTO users(id,username,password_hash,usertype) SELECT lower(hex(randomblob(16))),?1,?2,'admin' WHERE NOT EXISTS(SELECT 1 FROM users WHERE usertype='admin')", params![username, encoded]).map_err(database_error)?;
                if changed == 0 { return Err(StoreError::Conflict("administrator already initialized; use --reset-admin".into())); }
            }
            tx.commit().map_err(database_error)
        }).await
    }

    /// User type only distinguishes the administrator targeted by the local CLI.
    /// All provisioned users may sign in and have the same panel permissions.
    pub async fn auth_credentials(
        &self,
        username: &str,
    ) -> Result<Option<(String, String)>, StoreError> {
        let username = username.to_owned();
        self.execute(move |db| {
            db.query_row(
                "SELECT id,password_hash FROM users WHERE username=?1",
                [username],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(database_error)
        })
        .await
    }

    /// Compare the credential snapshot again inside the write transaction: a login
    /// racing a password reset must not be able to mint a session with the old hash.
    pub async fn auth_create_session(
        &self,
        id: &str,
        expected_hash: &str,
        digest: &str,
        expires: i64,
    ) -> Result<bool, StoreError> {
        let (id, expected_hash, digest) =
            (id.to_owned(), expected_hash.to_owned(), digest.to_owned());
        self.execute(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
            tx.execute("DELETE FROM login_sessions WHERE expires_at<=unixepoch()", []).map_err(database_error)?;
            let count = tx.execute("INSERT INTO login_sessions(token_digest,user_id,expires_at) SELECT ?1,id,?2 FROM users WHERE id=?3 AND password_hash=?4", params![digest, expires, id, expected_hash]).map_err(database_error)?;
            tx.commit().map_err(database_error)?;
            Ok(count == 1)
        }).await
    }

    pub async fn auth_session_actor(
        &self,
        digest: &str,
        now: i64,
    ) -> Result<Option<(String, String)>, StoreError> {
        let digest = digest.to_owned();
        self.execute(move |db| db.query_row("SELECT users.id,users.username FROM login_sessions JOIN users ON users.id=user_id WHERE token_digest=?1 AND expires_at>?2", params![digest, now], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(database_error)).await
    }

    pub async fn auth_revoke_session(&self, digest: &str) -> Result<(), StoreError> {
        let digest = digest.to_owned();
        self.execute(move |db| {
            db.execute("DELETE FROM login_sessions WHERE token_digest=?1", [digest])
                .map(|_| ())
                .map_err(database_error)
        })
        .await
    }
}
