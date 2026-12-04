#[cfg(feature = "rpc")]
mod endpoint;
#[cfg(feature = "rpc")]
pub(crate) mod near;
#[cfg(feature = "rpc")]
mod nonce_manager;
#[cfg(feature = "rpc")]
mod query;
#[cfg(feature = "rpc")]
mod rpc;
#[cfg(feature = "file-signer")]
mod signer;
#[cfg(feature = "rpc")]
mod signing;
#[cfg(all(test, feature = "rpc"))]
pub(crate) mod test_rpc;
#[cfg(feature = "rpc")]
mod transaction;
#[cfg(feature = "rpc")]
mod transport;

#[cfg(feature = "keyring")]
mod keyring;

#[cfg(feature = "rpc")]
pub use endpoint::RpcEndpoint;
#[cfg(feature = "rpc")]
pub use near::{Near, NearBuilder};
#[cfg(feature = "rpc")]
pub use query::TransactionStatusQuery;
#[cfg(feature = "rpc")]
pub use rpc::{RetryConfig, RpcClient};
#[cfg(feature = "file-signer")]
pub use signer::{from_credentials, from_credentials_file};
#[cfg(feature = "rpc")]
pub use signing::SigningNear;
#[cfg(feature = "rpc")]
pub use transaction::DelegateOptions;
#[cfg(feature = "rpc")]
pub use transport::{BoxFuture, RpcTransport, TransportResponse};

#[cfg(all(feature = "rpc", not(all(target_arch = "wasm32", target_os = "wasi"))))]
pub use transport::ReqwestTransport;
#[cfg(all(
    feature = "wasi-http",
    target_arch = "wasm32",
    target_os = "wasi",
    target_env = "p2"
))]
pub use transport::WasiHttpTransport;

#[cfg(feature = "keyring")]
pub use keyring::{KeyringCredential, read_keyring};
