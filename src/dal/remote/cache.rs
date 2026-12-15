use crate::{
    core::config::Config,
    domain::models::cache::{CacheError, CacheKey, Lifetime},
};
use redis::{AsyncConnectionConfig, FromRedisValue, aio::MultiplexedConnection};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
#[derive(Clone)]
pub struct RedisCache {
    client: Option<redis::Client>,
    connection: Arc<Mutex<Option<MultiplexedConnection>>>,
    timeout: Duration,
}
impl RedisCache {
    pub fn from_environment() -> Self {
        Self::new(
            std::env::var("CORTEX_REDIS_URL").ok().as_deref(),
            Config::cache_operation_timeout_from_env(),
        )
    }
    /// Reads only `CORTEX_TEST_REDIS_URL` for isolated cache tests.
    /// Returns `None` when unset or blank and never falls back to `CORTEX_REDIS_URL`.
    pub fn from_test_environment() -> Option<(String, Self)> {
        let url = std::env::var("CORTEX_TEST_REDIS_URL").ok()?;
        let url = url.trim().to_owned();
        if url.is_empty() {
            return None;
        }
        let cache = Self::new(Some(&url), Config::default().cache_operation_timeout);
        assert!(cache.is_configured(), "CORTEX_TEST_REDIS_URL is not valid");
        Some((url, cache))
    }
    pub fn new(url: Option<&str>, timeout: Duration) -> Self {
        Self {
            client: url.and_then(|url| redis::Client::open(url).ok()),
            connection: Default::default(),
            timeout,
        }
    }
    async fn connection(&self, force_reconnect: bool) -> Result<MultiplexedConnection, CacheError> {
        {
            let mut saved = self.connection.lock().await;
            if force_reconnect {
                *saved = None;
            } else if let Some(connection) = saved.as_ref() {
                return Ok(connection.clone());
            }
        }
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(self.timeout)
            .set_response_timeout(self.timeout);
        let client = self.client.as_ref().ok_or(CacheError::Unavailable)?;
        let connection = tokio::time::timeout(
            self.timeout,
            client.get_multiplexed_async_connection_with_config(&config),
        )
        .await
        .map_err(|_| CacheError::Unavailable)?
        .map_err(|_| CacheError::Unavailable)?;
        let mut saved = self.connection.lock().await;
        if let Some(existing) = saved.as_ref() {
            return Ok(existing.clone());
        }
        *saved = Some(connection.clone());
        Ok(connection)
    }
    pub(crate) async fn execute<T: FromRedisValue>(
        &self,
        command: &redis::Cmd,
    ) -> Result<T, CacheError> {
        for attempt in 0..2 {
            let mut connection = match self.connection(attempt > 0).await {
                Ok(conn) => conn,
                Err(_) if attempt == 0 => continue,
                Err(err) => return Err(err),
            };
            let outcome = tokio::time::timeout(
                self.timeout,
                command.query_async::<T>(&mut connection),
            )
            .await;
            match outcome {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(_)) | Err(_) => {
                    if let Ok(mut saved) = self.connection.try_lock() {
                        *saved = None;
                    }
                    if attempt == 0 {
                        continue;
                    }
                    return Err(CacheError::Unavailable);
                }
            }
        }
        Err(CacheError::Unavailable)
    }
    pub async fn put(
        &self,
        key: &CacheKey,
        value: &Value,
        lifetime: Lifetime,
    ) -> Result<(), CacheError> {
        let mut command = redis::cmd("SET");
        command
            .arg(key.name())
            .arg(serde_json::to_vec(value).expect("JSON value"))
            .arg("PX")
            .arg(lifetime.milliseconds());
        self.execute(&command).await
    }
    pub async fn get(&self, key: &CacheKey) -> Result<Option<Value>, CacheError> {
        let value: Option<Vec<u8>> = self.execute(redis::cmd("GET").arg(key.name())).await?;
        value
            .map(|v| serde_json::from_slice(&v).map_err(|_| CacheError::Unavailable))
            .transpose()
    }
    pub async fn remove(&self, key: &CacheKey) -> Result<(), CacheError> {
        let _: i64 = self.execute(redis::cmd("DEL").arg(key.name())).await?;
        Ok(())
    }
    pub fn is_configured(&self) -> bool {
        self.client.is_some()
    }
    pub async fn publish(&self, channel: &CacheKey, message: &str) -> Result<i64, CacheError> {
        self.execute(redis::cmd("PUBLISH").arg(channel.name()).arg(message))
            .await
    }
    pub async fn subscribe(&self, channel: &CacheKey) -> Result<redis::aio::PubSub, CacheError> {
        let client = self.client.as_ref().ok_or(CacheError::Unavailable)?;
        let mut pubsub = tokio::time::timeout(self.timeout, client.get_async_pubsub())
            .await
            .map_err(|_| CacheError::Unavailable)?
            .map_err(|_| CacheError::Unavailable)?;
        tokio::time::timeout(self.timeout, pubsub.subscribe(channel.name()))
            .await
            .map_err(|_| CacheError::Unavailable)?
            .map_err(|_| CacheError::Unavailable)?;
        Ok(pubsub)
    }
}

impl RedisCache {
    pub async fn get_many(&self, keys: &[CacheKey]) -> Result<Vec<Option<Value>>, CacheError> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        let values: Vec<Option<Vec<u8>>> = self
            .execute(redis::cmd("MGET").arg(keys.iter().map(CacheKey::name).collect::<Vec<_>>()))
            .await?;
        values
            .into_iter()
            .map(|v| {
                v.map(|v| serde_json::from_slice(&v).map_err(|_| CacheError::Unavailable))
                    .transpose()
            })
            .collect()
    }
    pub async fn add_usage(
        &self,
        actor: &str,
        hour: i64,
        usage: crate::domain::models::usage::Usage,
        lifetime: Lifetime,
    ) -> Result<(), CacheError> {
        let key = CacheKey::Usage {
            user: actor.into(),
            hour: hour.to_string(),
        };
        let script = "local raw=redis.call('GET',KEYS[1]); local v={input=0,output=0,images=0,audio=0}; if raw then v=cjson.decode(raw) end; v.input=v.input+tonumber(ARGV[2]); v.output=v.output+tonumber(ARGV[3]); v.images=v.images+tonumber(ARGV[4]); v.audio=v.audio+tonumber(ARGV[5]); redis.call('SET',KEYS[1],cjson.encode(v),'PX',ARGV[1]); return 1";
        let _: i64 = self
            .execute(
                redis::cmd("EVAL")
                    .arg(script)
                    .arg(1)
                    .arg(key.name())
                    .arg(lifetime.milliseconds())
                    .arg(usage.input)
                    .arg(usage.output)
                    .arg(usage.images)
                    .arg(usage.audio),
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::RedisCache;

    fn parse_resp_commands(buf: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(buf);
        let mut lines = text.split("\r\n").peekable();
        let mut cmds = Vec::new();
        while let Some(line) = lines.next() {
            if let Some(count_str) = line.strip_prefix('*')
                && let Ok(count) = count_str.parse::<usize>()
            {
                let mut first_arg = None;
                for i in 0..count {
                    let Some(len_line) = lines.next() else {
                        break;
                    };
                    let Some(val) = lines.next() else {
                        break;
                    };
                    if i == 0 && len_line.starts_with('$') {
                        first_arg = Some(val.to_ascii_uppercase());
                    }
                }
                if let Some(cmd) = first_arg {
                    cmds.push(cmd);
                }
            }
        }
        cmds
    }

    #[tokio::test]
    async fn redis_cache_retries_once_on_transient_stall_and_recovers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let eval_calls = Arc::new(AtomicUsize::new(0));
        let server_calls = eval_calls.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let calls = server_calls.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    'conn: loop {
                        let Ok(n) = socket.read(&mut buf).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        for cmd in parse_resp_commands(&buf[..n]) {
                            match cmd.as_str() {
                                "HELLO" => {
                                    let _ = socket.write_all(b"-ERR unknown command 'HELLO'\r\n").await;
                                }
                                "PING" => {
                                    let _ = socket.write_all(b"+PONG\r\n").await;
                                }
                                "CLIENT" | "SET" => {
                                    let _ = socket.write_all(b"+OK\r\n").await;
                                }
                                "EVAL" => {
                                    let count = calls.fetch_add(1, Ordering::SeqCst);
                                    if count == 0 {
                                        // Stall first EVAL past the 80 ms timeout and close so the
                                        // client reconnects cleanly on retry.
                                        tokio::time::sleep(Duration::from_millis(140)).await;
                                        break 'conn;
                                    }
                                    let _ = socket.write_all(b":1\r\n").await;
                                }
                                _ => {
                                    let _ = socket.write_all(b"+OK\r\n").await;
                                }
                            }
                        }
                    }
                });
            }
        });

        let url = format!("redis://{addr}");
        let cache = RedisCache::new(Some(&url), Duration::from_millis(80));
        let value: i64 = cache
            .execute(redis::cmd("EVAL").arg("return 1").arg(0))
            .await
            .expect("retry after single transient timeout succeeds");
        assert_eq!(value, 1);
        assert_eq!(eval_calls.load(Ordering::SeqCst), 2);
    }
}
