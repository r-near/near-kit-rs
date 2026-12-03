//! NEP-141 and NEP-171 token clients.

mod ft;
mod nft;
mod types;

pub use ft::*;
pub use nft::*;
pub use types::*;

// The constructors `#[contract]` clients build their views with.
use near_kit_primitives::__private::{view_decoded, view_json};
use serde::de::DeserializeOwned;

use crate::transaction::CodecError;
use crate::types::AccountId;
use crate::{View, Viewer};

/// A JSON view of `method` through a clone of `backend`, as a `#[contract]`
/// client builds one: it reads at the final block unless `.at(..)` says
/// otherwise, and sends `args`, or `{}` if there are none.
fn view<C, T>(
    backend: &C,
    contract_id: &AccountId,
    method: &'static str,
    args: Option<serde_json::Value>,
) -> View<'static, C, T>
where
    C: Viewer + Clone,
    T: DeserializeOwned,
{
    view_json(backend.clone(), contract_id.clone(), method, encode(args))
}

/// Like [`view`], with the JSON result turned into `T` by `decode`, for a
/// view that returns near-sdk's `U128` string as a `u128`.
fn view_mapped<C, T>(
    backend: &C,
    contract_id: &AccountId,
    method: &'static str,
    args: Option<serde_json::Value>,
    decode: fn(&[u8]) -> Result<T, CodecError>,
) -> View<'static, C, T>
where
    C: Viewer + Clone,
{
    view_decoded(
        backend.clone(),
        contract_id.clone(),
        method,
        encode(args),
        decode,
    )
}

fn encode(args: Option<serde_json::Value>) -> Result<Vec<u8>, CodecError> {
    match args {
        Some(args) => Ok(serde_json::to_vec(&args)?),
        None => Ok(b"{}".to_vec()),
    }
}

/// Decode a JSON view result as [`View::json`] does: empty bytes read as
/// `null`.
fn json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, CodecError> {
    let bytes = if bytes.is_empty() { b"null" } else { bytes };
    Ok(serde_json::from_slice(bytes)?)
}

#[cfg(test)]
pub(crate) mod mock {
    //! A backend that answers views from a table and records what it sends.

    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use crate::rpc::{BlockReference, SendTxResponse, ViewFunctionResult};
    use crate::types::{AccountId, AccountIdRef, Action, CryptoHash};
    use crate::{TxSender, Viewer};

    #[derive(Clone, Default)]
    pub(crate) struct Mock {
        pub views: Arc<Mutex<HashMap<&'static str, serde_json::Value>>>,
        pub seen: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
        pub blocks: Arc<Mutex<Vec<BlockReference>>>,
    }

    impl Mock {
        pub fn answer(self, method: &'static str, value: serde_json::Value) -> Self {
            self.views.lock().unwrap().insert(method, value);
            self
        }
    }

    impl Viewer for Mock {
        type ViewError = String;

        async fn view_function(
            &self,
            _contract_id: &AccountIdRef,
            method: &str,
            args: &[u8],
            block: BlockReference,
        ) -> Result<ViewFunctionResult, String> {
            self.blocks.lock().unwrap().push(block);
            let args = if args.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_slice(args).unwrap()
            };
            self.seen.lock().unwrap().push((method.to_owned(), args));
            let value = self.views.lock().unwrap().get(method).cloned();
            let value = value.ok_or_else(|| format!("no answer for {method}"))?;
            Ok(ViewFunctionResult::new(
                serde_json::to_vec(&value).unwrap(),
                1,
                CryptoHash::ZERO,
            ))
        }
    }

    /// The actions of a transaction the mock didn't send.
    pub(crate) struct Sent(Vec<Action>);

    /// A placeholder: nothing was sent.
    impl From<Sent> for SendTxResponse {
        fn from(_: Sent) -> Self {
            SendTxResponse::new(CryptoHash::ZERO, "mock.near".parse().unwrap(), None)
        }
    }

    impl TxSender for Mock {
        type Output = Sent;
        type SendError = crate::transaction::CodecError;

        fn account_id(&self) -> &AccountId {
            unimplemented!("tokens never ask for the sender")
        }

        fn chain_id(&self) -> &str {
            unimplemented!("tokens never ask for the chain")
        }

        async fn send(
            &self,
            _receiver_id: AccountId,
            actions: Vec<Action>,
        ) -> Result<Sent, crate::transaction::CodecError> {
            Ok(Sent(actions))
        }
    }

    /// The JSON arguments, deposit and gas of a single sent function call.
    pub(crate) fn sent_call(sent: Sent) -> (String, serde_json::Value, u128, u64) {
        let Sent(actions) = sent;
        assert_eq!(actions.len(), 1);
        match actions.into_iter().next().unwrap() {
            Action::FunctionCall(call) => (
                call.method_name.clone(),
                serde_json::from_slice(&call.args).unwrap(),
                call.deposit.as_yoctonear(),
                call.gas.as_gas(),
            ),
            action => panic!("expected function call, got {action:?}"),
        }
    }
}
