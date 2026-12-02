use anyhow::Context;
use redis::{
    Cmd,
    aio::ConnectionLike,
};
use serde::de::DeserializeOwned;

// Structs

/// Values written by the TypeScript pack's msgpack Redis storage (`storages/redis/msgpack`).
#[derive(Debug)]
pub struct RedisMsgpackStorage;

impl RedisMsgpackStorage {
    pub async fn get_item<T: DeserializeOwned>(
        connection: &mut (impl ConnectionLike + Send + Sync),
        key: &str,
    ) -> anyhow::Result<Option<T>> {
        const GET: &str = "GET";

        let raw_value: Option<Vec<u8>> = Cmd::with_capacity(2, GET.len() + key.len())
            .arg(GET)
            .arg(key)
            .query_async(connection)
            .await?;

        raw_value
            .map(|raw_value| rmp_serde::from_slice(&raw_value).context("failed to decode redis msgpack value"))
            .transpose()
    }
}
