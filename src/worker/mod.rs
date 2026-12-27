pub mod jobs;
pub mod notifications_job;
pub mod report_jobs;

use redis::aio::ConnectionManager;
use redis::Script;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Atomic Lua script that releases a Redis distributed lock only if the stored
/// value matches the caller's unique owner token.
const RELEASE_LOCK_LUA: &str = r#"
if redis.call("GET", KEYS[1]) == ARGV[1] then
    return redis.call("DEL", KEYS[1])
else
    return 0
end
"#;

#[derive(Debug, Clone)]
pub struct RedisLockGuard {
    pub key: String,
    pub token: String,
}

/// Acquires a distributed lock via `SET key uuid NX EX ttl_seconds`.
pub async fn acquire_lock(
    conn: &mut ConnectionManager,
    key: &str,
    ttl_seconds: u64,
) -> AppResult<Option<RedisLockGuard>> {
    let token = Uuid::new_v4().to_string();
    let res: Option<String> = redis::cmd("SET")
        .arg(key)
        .arg(&token)
        .arg("NX")
        .arg("EX")
        .arg(ttl_seconds)
        .query_async(conn)
        .await
        .map_err(|e| AppError::Internal(format!("redis lock acquire error: {e}")))?;

    if res.as_deref() == Some("OK") {
        Ok(Some(RedisLockGuard {
            key: key.to_owned(),
            token,
        }))
    } else {
        Ok(None)
    }
}

/// Releases a distributed lock atomically via Lua script.
pub async fn release_lock(conn: &mut ConnectionManager, guard: &RedisLockGuard) -> AppResult<bool> {
    let script = Script::new(RELEASE_LOCK_LUA);
    let deleted: i64 = script
        .key(&guard.key)
        .arg(&guard.token)
        .invoke_async(conn)
        .await
        .map_err(|e| AppError::Internal(format!("redis lock release error: {e}")))?;
    Ok(deleted == 1)
}
