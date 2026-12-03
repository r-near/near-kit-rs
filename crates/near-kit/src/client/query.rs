//! The awaitable [`Near::tx_status`](crate::Near::tx_status) query.

use std::future::IntoFuture;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::error::Error;
use crate::types::{AccountId, CryptoHash, Submitted, WaitLevel};

use super::rpc::RpcClient;

/// Awaitable query for transaction execution status.
///
/// Created by [`Near::tx_status`](crate::Near::tx_status). Awaiting it
/// directly uses [`Submitted`], which asks the node for its current progress
/// without waiting for a new execution milestone. Use
/// [`wait_until`](Self::wait_until) to block until a specific type-safe level.
/// The selected wait-level type also determines the response type.
#[must_use = "transaction status queries do nothing unless awaited"]
pub struct TransactionStatusQuery<W: WaitLevel = Submitted> {
    rpc: Arc<RpcClient>,
    tx_hash: CryptoHash,
    sender_id: AccountId,
    _marker: PhantomData<W>,
}

impl TransactionStatusQuery {
    pub(crate) fn new(rpc: Arc<RpcClient>, tx_hash: CryptoHash, sender_id: AccountId) -> Self {
        Self {
            rpc,
            tx_hash,
            sender_id,
            _marker: PhantomData,
        }
    }
}

impl<W: WaitLevel> TransactionStatusQuery<W> {
    /// Select the execution wait level and corresponding response type.
    pub fn wait_until<W2: WaitLevel>(self) -> TransactionStatusQuery<W2> {
        TransactionStatusQuery {
            rpc: self.rpc,
            tx_hash: self.tx_hash,
            sender_id: self.sender_id,
            _marker: PhantomData,
        }
    }
}

impl<W: WaitLevel> IntoFuture for TransactionStatusQuery<W> {
    type Output = Result<W::Response, Error>;
    type IntoFuture = super::transport::BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let response = self
                .rpc
                .tx_status(&self.tx_hash, &self.sender_id, W::STATUS)
                .await?;
            Ok(W::convert(response, &self.sender_id)?)
        })
    }
}
