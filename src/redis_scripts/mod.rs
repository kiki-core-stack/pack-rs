//! Pass the connection key as `KEYS[1]` and the expected connection identity as `ARGV[1]`.
//! The expiry scripts take the TTL in seconds as `ARGV[2]`. The ownership check and mutation
//! are atomic. A return value of 1 indicates success and 0 indicates an ownership mismatch, or a missing key
//! for the scripts that do not claim it.

use std::sync::LazyLock;

use redis::Script;

pub static COMPARE_AND_DELETE: LazyLock<Script> = LazyLock::new(|| Script::new(include_str!("compare_and_delete.lua")));

pub static COMPARE_AND_EXPIRE: LazyLock<Script> = LazyLock::new(|| Script::new(include_str!("compare_and_expire.lua")));

/// Also claims an absent key: sets it to `ARGV[1]` with the TTL and returns 1.
pub static COMPARE_AND_EXPIRE_OR_CLAIM: LazyLock<Script> =
    LazyLock::new(|| Script::new(include_str!("compare_and_expire_or_claim.lua")));
