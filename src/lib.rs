#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod api;
pub mod constants;
pub mod enums;
#[cfg(feature = "redis")]
pub mod redis_keys;
#[cfg(feature = "redis")]
pub mod redis_scripts;
pub mod storages;
pub mod structs;

#[cfg(test)]
const _: fn() = || {
    fn shared<T: Send + Sync + Unpin>() {}

    fn response_error<T: std::error::Error + Send + Sync + Unpin>() {}

    fn send<T: Send>(_: T) {}

    shared::<api::client::ApiClient>();
    shared::<api::client::RawApiResponse>();
    response_error::<api::client::ApiResponseError>();
    let _ = |client: &api::client::ApiClient, request_builder: fn() -> reqwest::RequestBuilder| {
        send(client.get::<()>(""));
        send(client.patch::<(), ()>("", None));
        send(client.post::<(), ()>("", None));
        send(client.request::<()>(request_builder()));
        send(client.request_raw(request_builder()));
        send(client.request_raw_with_max_response_body_bytes(request_builder(), 0));
        send(client.request_with_max_response_body_bytes::<()>(request_builder(), 0));
    };

    #[cfg(feature = "redis")]
    {
        shared::<storages::redis::msgpack::RedisMsgpackStorage>();
        let _ = |connection: &mut redis::aio::MultiplexedConnection| {
            send(storages::redis::msgpack::RedisMsgpackStorage::get_item::<()>(
                connection, "",
            ));
        };
    }
};
