#![cfg(feature = "rpc")]

use std::sync::{Arc, Mutex};

use near_kit::rpc::{BoxFuture, RpcError, RpcTransport, TransportResponse, ViewFunctionResult};
use near_kit::transaction::CodecError;
use near_kit::{ContractError, View};
use near_kit::{CryptoHash, Error, Near, account};
use serde_json::{Value, json};

type Requests = Arc<Mutex<Vec<Value>>>;

struct ResponseTransport {
    response: Vec<u8>,
    requests: Requests,
}

impl RpcTransport for ResponseTransport {
    fn post_json(
        &self,
        _url: &str,
        _headers: &[(String, String)],
        body: Vec<u8>,
    ) -> BoxFuture<'_, Result<TransportResponse, RpcError>> {
        self.requests
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&body).unwrap());
        let body = self.response.clone();
        Box::pin(async move { Ok(TransportResponse::new(200, body)) })
    }
}

fn client(bytes: Vec<u8>) -> (Near, Requests) {
    let requests = Requests::default();
    let response = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "result": bytes,
            "logs": ["view evaluated"],
            "block_height": 42,
            "block_hash": CryptoHash::from_bytes([7; 32]),
        }
    }))
    .unwrap();
    let near = Near::testnet()
        .transport(ResponseTransport {
            response,
            requests: requests.clone(),
        })
        .build();
    (near, requests)
}

fn assert_metadata<T>(result: &ViewFunctionResult<T>) {
    assert_eq!(result.block_height, 42);
    assert_eq!(result.block_hash, CryptoHash::from_bytes([7; 32]));
    assert_eq!(result.logs, ["view evaluated"]);
}

#[tokio::test]
async fn json_value_and_metadata_come_from_one_selected_block_query() {
    let (near, requests) = client(b"123".to_vec());
    let result = near
        .view::<u64>(account!("counter.testnet"), "get_count")
        .args_raw(b"{}")
        .at(CryptoHash::from_bytes([7; 32]))
        .with_metadata()
        .await
        .unwrap();
    assert_eq!(result.result, 123);
    assert_metadata(&result);
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["method"], "EXPERIMENTAL_call_function");
        assert_eq!(requests[0]["params"]["account_id"], "counter.testnet");
        assert_eq!(requests[0]["params"]["method_name"], "get_count");
        assert_eq!(requests[0]["params"]["args_base64"], "e30=");
        assert_eq!(
            requests[0]["params"]["block_id"],
            CryptoHash::from_bytes([7; 32]).to_string()
        );
    }
    let plain: u64 = near
        .view(account!("counter.testnet"), "get_count")
        .await
        .unwrap();
    assert_eq!(plain, result.result);
}

#[tokio::test]
async fn borsh_value_preserves_metadata_and_plain_await() {
    let (near, requests) = client(borsh::to_vec(&123_u64).unwrap());
    let result = View::<_, u64>::borsh(near.clone(), account!("counter.testnet"), "get_count")
        .at(42)
        .with_metadata()
        .await
        .unwrap();
    assert_eq!(result.result, 123);
    assert_metadata(&result);
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(requests.lock().unwrap()[0]["params"]["block_id"], 42);
    let plain: u64 = View::borsh(near.clone(), account!("counter.testnet"), "get_count")
        .await
        .unwrap();
    assert_eq!(plain, result.result);
}

#[tokio::test]
async fn empty_json_response_still_decodes_as_null() {
    let (near, _) = client(Vec::new());
    let unit: ViewFunctionResult<()> = near
        .view(account!("counter.testnet"), "empty")
        .with_metadata()
        .await
        .unwrap();
    assert_metadata(&unit);
    let optional: ViewFunctionResult<Option<u64>> = near
        .view(account!("counter.testnet"), "empty")
        .with_metadata()
        .await
        .unwrap();
    assert_eq!(optional.result, None);
}

#[tokio::test]
async fn decoding_errors_keep_their_json_and_borsh_variants() {
    let (near, _) = client(vec![255]);
    let json = near
        .view::<u64>(account!("counter.testnet"), "invalid")
        .with_metadata()
        .await
        .unwrap_err();
    assert!(matches!(json, ContractError::Codec(CodecError::Json(_))));
    assert!(matches!(Error::from(json), Error::Json(_)));

    let borsh = View::<_, u64>::borsh(near.clone(), account!("counter.testnet"), "invalid")
        .with_metadata()
        .await
        .unwrap_err();
    assert!(matches!(borsh, ContractError::Codec(CodecError::Borsh(_))));
    assert!(matches!(Error::from(borsh), Error::Borsh(_)));
}

struct InvalidArgs;

impl serde::Serialize for InvalidArgs {
    fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("invalid arguments"))
    }
}

#[tokio::test]
async fn invalid_arguments_fail_before_sending_a_request() {
    let (near, requests) = client(b"123".to_vec());
    assert!(matches!(
        near.view::<u64>(account!("counter.testnet"), "get_count")
            .args(InvalidArgs)
            .with_metadata()
            .await,
        Err(ContractError::Codec(CodecError::Json(_)))
    ));
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_argument_json_views_send_an_empty_object_and_borsh_views_nothing() {
    let (near, requests) = client(b"null".to_vec());
    let _: Option<u64> = near
        .view(account!("counter.testnet"), "get_count")
        .await
        .unwrap();
    let (near, borsh_requests) = client(vec![0]);
    let _: Option<u64> = View::borsh(near, account!("counter.testnet"), "get_count")
        .await
        .unwrap();

    // `e30=` is base64 for `{}`.
    assert_eq!(requests.lock().unwrap()[0]["params"]["args_base64"], "e30=");
    assert_eq!(
        borsh_requests.lock().unwrap()[0]["params"]["args_base64"],
        ""
    );
}

#[tokio::test]
async fn views_accept_a_block_reference() {
    use near_kit::rpc::{BlockReference, Finality, SyncCheckpoint};

    let (near, requests) = client(borsh::to_vec(&123_u64).unwrap());
    let hash = CryptoHash::from_bytes([7; 32]);
    let pinned = BlockReference::Hash(hash);
    let view = || View::<_, u64>::borsh(near.clone(), account!("counter.testnet"), "get_count");

    let at_hash: u64 = view().at(pinned).await.unwrap();
    let at_genesis: u64 = view()
        .at(BlockReference::SyncCheckpoint(SyncCheckpoint::Genesis))
        .await
        .unwrap();
    let _: u64 = view().at(42_u64).await.unwrap();
    let _: u64 = view().at(Finality::Optimistic).await.unwrap();
    assert_eq!((at_hash, at_genesis), (123, 123));

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0]["params"]["block_id"], hash.to_string());
    assert_eq!(requests[1]["params"]["sync_checkpoint"], "genesis");
    assert_eq!(requests[2]["params"]["block_id"], 42);
    assert_eq!(requests[3]["params"]["finality"], "optimistic");
}

#[cfg(feature = "contracts")]
#[tokio::test]
async fn generated_borsh_views_can_be_pinned_to_a_block() {
    #[near_kit::contract(borsh)]
    trait BorshCounter {
        fn get_count(&self) -> u64;
    }

    let (near, requests) = client(borsh::to_vec(&5_u64).unwrap());
    let counter = near.contract::<BorshCounter>(account!("counter.testnet"));
    let hash = CryptoHash::from_bytes([7; 32]);
    let result = counter.get_count().at(hash).with_metadata().await.unwrap();
    assert_eq!(result.result, 5);
    assert_eq!(
        requests.lock().unwrap()[0]["params"]["block_id"],
        hash.to_string()
    );
}

#[cfg(feature = "contracts")]
#[tokio::test]
async fn generated_contract_views_expose_metadata_without_macro_changes() {
    #[near_kit::contract]
    trait Counter {
        fn get_count(&self) -> u64;
    }

    let (near, _) = client(b"123".to_vec());
    let counter = near.contract::<Counter>(account!("counter.testnet"));
    let result = counter.get_count().with_metadata().await.unwrap();
    assert_eq!(result.result, 123);
    assert_metadata(&result);
}

/// The token clients' views go through the same `View` over the RPC: they
/// read the final block unless `.at(..)` picks another, and NEP-181 supplies
/// decode as `U128` strings above `u64::MAX`.
#[tokio::test]
async fn token_views_read_final_and_decode_nep_181_supplies_as_u128() {
    use near_kit::rpc::Finality;
    use near_kit::standards::NonFungibleToken;

    let above_u64 = u128::from(u64::MAX) + 1;
    let (near, requests) = client(json!(above_u64.to_string()).to_string().into_bytes());
    let nft = near.contract::<NonFungibleToken>(account!("nft.testnet"));

    assert_eq!(nft.total_supply().await.unwrap(), above_u64);
    assert_eq!(
        nft.supply_for_owner(account!("alice.testnet"))
            .at(Finality::Optimistic)
            .await
            .unwrap(),
        above_u64
    );

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0]["params"]["method_name"], "nft_total_supply");
    assert_eq!(requests[0]["params"]["finality"], "final");
    assert_eq!(requests[1]["params"]["method_name"], "nft_supply_for_owner");
    assert_eq!(requests[1]["params"]["finality"], "optimistic");
}
