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

#[cfg(test)]
mod tests {
    use redis::{
        Arg,
        Pipeline,
        RedisFuture,
        Value,
    };

    use super::*;

    const KEY: &str = "session:測試\0device";

    struct Reply(Value);

    impl ConnectionLike for Reply {
        fn req_packed_command<'a>(&'a mut self, command: &'a Cmd) -> RedisFuture<'a, Value> {
            assert_eq!(
                command.args_iter().collect::<Vec<_>>(),
                [Arg::Simple(b"GET".as_slice()), Arg::Simple(KEY.as_bytes())]
            );

            Box::pin(std::future::ready(Ok(self.0.clone())))
        }

        fn req_packed_commands<'a>(&'a mut self, _: &'a Pipeline, _: usize, _: usize) -> RedisFuture<'a, Vec<Value>> {
            unreachable!("unexpected pipeline")
        }

        fn get_db(&self) -> i64 {
            14
        }
    }

    #[tokio::test]
    async fn decodes_present_values_and_preserves_missing_keys() {
        for (reply, expected) in [
            (Value::Nil, None),
            (Value::BulkString(vec![0xcd, 0x01, 0x00]), Some(256_u16)),
        ] {
            assert_eq!(
                RedisMsgpackStorage::get_item(&mut Reply(reply), KEY).await.unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn reports_truncated_msgpack() {
        let error = RedisMsgpackStorage::get_item::<u16>(&mut Reply(Value::BulkString(vec![0xcd, 0x01])), KEY)
            .await
            .unwrap_err();

        assert_eq!(error.to_string(), "failed to decode redis msgpack value");
        std::assert_matches!(
            error.downcast_ref::<rmp_serde::decode::Error>(),
            Some(rmp_serde::decode::Error::InvalidDataRead(_))
        );
    }
}
