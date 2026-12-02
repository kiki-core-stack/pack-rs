#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod api;
pub mod constants;
pub mod enums;
pub mod redis_keys;
#[cfg(feature = "redis")]
pub mod redis_scripts;
pub mod storages;
pub mod structs;

#[cfg(test)]
const _: fn() = || {
    fn shared<T: Send + Sync + Unpin>() {}

    fn response_error<T: std::error::Error + Send + Sync + Unpin>() {}

    shared::<api::client::ApiClient>();
    shared::<api::client::RawApiResponse>();
    response_error::<api::client::ApiResponseError>();
    #[cfg(feature = "redis")]
    shared::<storages::redis::msgpack::RedisMsgpackStorage>();
};
