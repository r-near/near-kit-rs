//! Non-fungible token client (NEP-171).

use crate::trace;
// The constructor `#[contract]` clients build their calls with.
use near_kit_primitives::__private::call as call_through;
use serde_json::json;

use crate::Near;
use crate::json_types::U128;
use crate::transaction::FunctionCall;
use crate::types::{AccountId, Gas, NearToken};
use crate::{Call, View};
use crate::{Contract, TxSender, Viewer};

use super::types::{NftContractMetadata, NftToken};
use super::{json, view, view_mapped};

/// A NEP-171 non-fungible token contract.
///
/// The marker for [`Near::contract`](crate::Near::contract) and
/// [`SigningNear::contract`](crate::SigningNear::contract), like the unit
/// struct `#[contract]` generates. Its client is [`NonFungibleTokenClient`];
/// for another backend, use [`Contract::client`].
///
/// # Example
///
/// ```rust,no_run
/// use near_kit::*;
/// use near_kit::standards::NonFungibleToken;
///
/// # async fn example(near: Near) -> Result<(), near_kit::Error> {
/// let nft = near.contract::<NonFungibleToken>(account!("nft-contract.near"));
///
/// // Get contract metadata
/// let meta = nft.metadata().await?;
/// println!("Collection: {}", meta.name);
///
/// // Get a specific token
/// if let Some(token) = nft.token("token-123").await? {
///     println!("Owner: {}", token.owner_id);
/// }
///
/// // List tokens owned by an account
/// let tokens = nft.tokens_for_owner(account!("alice.near"), None, Some(10)).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct NonFungibleToken;

/// Client for a NEP-171 non-fungible token contract, over a backend `C`.
///
/// Views need `C: Viewer + Clone` and return a [`View`], as a `#[contract]`
/// client's do: it reads at the final block unless
/// [`at`](View::at) says otherwise. Calls need `C: TxSender + Clone` and
/// return a [`Call`] that sends one transaction when awaited.
/// `near.contract::<NonFungibleToken>(id)` gives a read-only client and
/// `alice.contract::<NonFungibleToken>(id)` one that can also send.
///
/// Every view reads the contract; nothing is cached. Keep the
/// [`metadata`](Self::metadata) around if you need it more than once.
#[derive(Clone)]
pub struct NonFungibleTokenClient<C = Near> {
    backend: C,
    contract_id: AccountId,
}

impl Contract for NonFungibleToken {
    type Client<C> = NonFungibleTokenClient<C>;

    fn client<C>(backend: C, contract_id: AccountId) -> NonFungibleTokenClient<C> {
        NonFungibleTokenClient {
            backend,
            contract_id,
        }
    }
}

impl<C> NonFungibleTokenClient<C> {
    /// Get the contract ID.
    pub fn contract_id(&self) -> &AccountId {
        &self.contract_id
    }

    /// The backend this client sends through: the [`Near`] or
    /// [`SigningNear`](crate::SigningNear) it was built from, or the backend
    /// given to [`Contract::client`].
    ///
    /// A helper that takes the client can reach the backend through it
    /// instead of taking it as a second parameter.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use near_kit::*;
    /// use near_kit::standards::NonFungibleTokenClient;
    ///
    /// // Gives a token to bob and logs who sent it.
    /// async fn give_to_bob(
    ///     nft: &NonFungibleTokenClient<SigningNear>,
    ///     token_id: &str,
    /// ) -> Result<(), Error> {
    ///     nft.transfer(account!("bob.near"), token_id, None).await?.result()?;
    ///     println!("{} gave {token_id} to bob", nft.backend().account_id());
    ///     Ok(())
    /// }
    /// ```
    pub fn backend(&self) -> &C {
        &self.backend
    }

    /// The backend and contract account this client was built from, for
    /// code that needs them owned; [`Contract::client`] builds the client
    /// again from the parts.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use near_kit::*;
    /// use near_kit::standards::NonFungibleToken;
    ///
    /// # fn example(alice: SigningNear) {
    /// let nft = alice.contract::<NonFungibleToken>(account!("nft.near"));
    /// let (alice, nft_id) = nft.into_parts();
    /// let tx = alice.transaction(nft_id);
    /// # let _ = tx;
    /// # }
    /// ```
    pub fn into_parts(self) -> (C, AccountId) {
        (self.backend, self.contract_id)
    }
}

impl<C: Viewer + Clone> NonFungibleTokenClient<C> {
    /// Get contract metadata (nft_metadata).
    pub fn metadata(&self) -> View<'static, C, NftContractMetadata> {
        view(&self.backend, &self.contract_id, "nft_metadata", None)
    }

    /// Get a specific token by ID (nft_token).
    ///
    /// Returns `None` if the token doesn't exist.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::standards::NonFungibleToken;
    /// # async fn example(near: Near) -> Result<(), near_kit::Error> {
    /// let nft = near.contract::<NonFungibleToken>(account!("nft-contract.near"));
    ///
    /// if let Some(token) = nft.token("token-123").await? {
    ///     println!("Token {} owned by {}", token.token_id, token.owner_id);
    ///     if let Some(meta) = &token.metadata {
    ///         println!("Title: {:?}", meta.title);
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn token(&self, token_id: impl AsRef<str>) -> View<'static, C, Option<NftToken>> {
        view(
            &self.backend,
            &self.contract_id,
            "nft_token",
            Some(json!({ "token_id": token_id.as_ref() })),
        )
    }

    /// Get tokens owned by an account (nft_tokens_for_owner).
    ///
    /// Supports pagination via `from_index` and `limit`.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::standards::NonFungibleToken;
    /// # async fn example(near: Near) -> Result<(), near_kit::Error> {
    /// let nft = near.contract::<NonFungibleToken>(account!("nft-contract.near"));
    ///
    /// // Get first 10 tokens
    /// let tokens = nft.tokens_for_owner(account!("alice.near"), None, Some(10)).await?;
    /// for token in &tokens {
    ///     println!("Token: {}", token.token_id);
    /// }
    ///
    /// // Get next 10 tokens
    /// let more = nft
    ///     .tokens_for_owner(account!("alice.near"), Some(10), Some(10))
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn tokens_for_owner(
        &self,
        account_id: impl Into<AccountId>,
        from_index: Option<u64>,
        limit: Option<u64>,
    ) -> View<'static, C, Vec<NftToken>> {
        let account_id = account_id.into();
        let mut args = json!({ "account_id": account_id });
        if let Some(from_index) = from_index {
            args["from_index"] = from_index.to_string().into();
        }
        if let Some(limit) = limit {
            args["limit"] = limit.into();
        }
        view(
            &self.backend,
            &self.contract_id,
            "nft_tokens_for_owner",
            Some(args),
        )
    }

    /// Get total supply of tokens (nft_total_supply, NEP-181).
    ///
    /// NEP-181 returns the count as near-sdk's `U128` string.
    pub fn total_supply(&self) -> View<'static, C, u128> {
        view_mapped(
            &self.backend,
            &self.contract_id,
            "nft_total_supply",
            None,
            |bytes| json(bytes).map(|U128(supply)| supply),
        )
    }

    /// Get token supply for an owner (nft_supply_for_owner, NEP-181).
    pub fn supply_for_owner(&self, account_id: impl Into<AccountId>) -> View<'static, C, u128> {
        let account_id = account_id.into();
        view_mapped(
            &self.backend,
            &self.contract_id,
            "nft_supply_for_owner",
            Some(json!({ "account_id": account_id })),
            |bytes| json(bytes).map(|U128(supply)| supply),
        )
    }
}

impl<C: TxSender + Clone> NonFungibleTokenClient<C> {
    fn call(&self, function_call: FunctionCall) -> Call<'static, C> {
        call_through(
            self.backend.clone(),
            self.contract_id.clone(),
            function_call,
        )
    }

    /// Transfer an NFT to a receiver (nft_transfer), with an optional memo.
    ///
    /// # Security
    ///
    /// This automatically attaches 1 yoctoNEAR as required by NEP-171 for
    /// security (prevents function-call access key abuse).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::standards::NonFungibleToken;
    /// # async fn example(alice: SigningNear) -> Result<(), near_kit::Error> {
    /// let nft = alice.contract::<NonFungibleToken>(account!("nft-contract.near"));
    ///
    /// nft.transfer(account!("bob.near"), "token-123", None).await?.result()?;
    /// nft.transfer(account!("bob.near"), "token-456", Some("gift".into()))
    ///     .await?.result()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn transfer(
        &self,
        receiver_id: impl Into<AccountId>,
        token_id: impl AsRef<str>,
        memo: Option<String>,
    ) -> Call<'static, C> {
        self.nft_transfer(receiver_id.into(), token_id.as_ref(), None, memo)
    }

    /// Transfer an NFT as an approved account (nft_transfer with
    /// `approval_id`), with an optional memo.
    pub fn transfer_with_approval(
        &self,
        receiver_id: impl Into<AccountId>,
        token_id: impl AsRef<str>,
        approval_id: u64,
        memo: Option<String>,
    ) -> Call<'static, C> {
        self.nft_transfer(
            receiver_id.into(),
            token_id.as_ref(),
            Some(approval_id),
            memo,
        )
    }

    fn nft_transfer(
        &self,
        receiver_id: AccountId,
        token_id: &str,
        approval_id: Option<u64>,
        memo: Option<String>,
    ) -> Call<'static, C> {
        trace::debug!(contract = %self.contract_id, token_id, receiver = %receiver_id, "nft_transfer");

        let mut args = json!({ "receiver_id": receiver_id, "token_id": token_id });
        if let Some(approval_id) = approval_id {
            args["approval_id"] = approval_id.into();
        }
        if let Some(memo) = memo {
            args["memo"] = memo.into();
        }
        self.call(
            FunctionCall::new("nft_transfer")
                .args(args)
                .deposit(NearToken::from_yoctonear(1))
                .gas(Gas::from_tgas(30)),
        )
    }

    /// Transfer an NFT with a callback to the receiver (nft_transfer_call),
    /// with an optional memo. `msg` is passed to the receiver's
    /// `nft_on_transfer`.
    ///
    /// `.result()?` (or `.checked()?`) doesn't tell you the receiver kept the token: if
    /// `nft_on_transfer` fails, the contract's `nft_resolve_transfer`
    /// callback handles the failure and tries to return the token to the
    /// sender, so the transaction still succeeds. It can't return a token the
    /// receiver already moved, so check the `bool` the call returns: `false`
    /// means the token went back to the sender;
    /// [`receipt_failures`](crate::rpc::FinalExecutionOutcome::receipt_failures)
    /// shows why `nft_on_transfer` failed.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::standards::NonFungibleToken;
    /// # async fn example(alice: SigningNear) -> Result<(), Box<dyn std::error::Error>> {
    /// let nft = alice.contract::<NonFungibleToken>(account!("nft-contract.near"));
    ///
    /// let outcome = nft
    ///     .transfer_call(
    ///         account!("marketplace.near"),
    ///         "token-123",
    ///         None,
    ///         r#"{"action":"list","price":"10"}"#,
    ///     )
    ///     .await?;
    /// // `false` if the token went back to the sender.
    /// let transferred: bool = outcome.json()?;
    /// if !transferred {
    ///     let reason = outcome.receipt_failures().next().map(|e| e.to_string());
    ///     return Err(format!("the token came back ({reason:?})").into());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn transfer_call(
        &self,
        receiver_id: impl Into<AccountId>,
        token_id: impl AsRef<str>,
        memo: Option<String>,
        msg: impl Into<String>,
    ) -> Call<'static, C> {
        let receiver_id = receiver_id.into();
        let token_id = token_id.as_ref();
        trace::debug!(contract = %self.contract_id, token_id, receiver = %receiver_id, "nft_transfer_call");

        let mut args = json!({
            "receiver_id": receiver_id,
            "token_id": token_id,
            "msg": msg.into(),
        });
        if let Some(memo) = memo {
            args["memo"] = memo.into();
        }
        self.call(
            FunctionCall::new("nft_transfer_call")
                .args(args)
                .deposit(NearToken::from_yoctonear(1))
                .gas(Gas::from_tgas(100)),
        )
    }
}

impl<C> std::fmt::Debug for NonFungibleTokenClient<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NonFungibleTokenClient")
            .field("contract_id", &self.contract_id)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ContractError;
    use crate::account;
    use crate::rpc::{BlockReference, Finality};
    use crate::tokens::mock::{Mock, sent_call};

    #[tokio::test]
    async fn views_send_nep_171_arguments_and_decode_string_supplies() {
        let mock = Mock::default()
            .answer("nft_token", serde_json::Value::Null)
            .answer("nft_tokens_for_owner", json!([]))
            .answer("nft_total_supply", json!("12"))
            .answer("nft_supply_for_owner", json!("3"));
        let nft = NonFungibleToken::client(mock.clone(), account!("nft.near"));

        assert!(nft.token("token-1").await.unwrap().is_none());
        assert!(
            nft.tokens_for_owner(account!("alice.near"), Some(10), Some(5))
                .await
                .unwrap()
                .is_empty()
        );
        nft.tokens_for_owner(account!("alice.near"), None, None)
            .await
            .unwrap();
        assert_eq!(nft.total_supply().await.unwrap(), 12);
        assert_eq!(
            nft.supply_for_owner(account!("alice.near")).await.unwrap(),
            3
        );

        let seen = mock.seen.lock().unwrap().clone();
        assert_eq!(
            seen.into_iter().map(|(_, args)| args).collect::<Vec<_>>(),
            [
                json!({"token_id": "token-1"}),
                json!({"account_id": "alice.near", "from_index": "10", "limit": 5}),
                json!({"account_id": "alice.near"}),
                json!({}),
                json!({"account_id": "alice.near"}),
            ]
        );
    }

    /// Supplies are a decimal string up to `u128::MAX` (near-sdk's `U128`,
    /// what NEP-181 and near-contract-standards return).
    #[tokio::test]
    async fn supplies_decode_as_near_sdk_u128_strings() {
        let above_u64 = u128::from(u64::MAX) + 1;
        let cases = [
            (json!("0"), Some(0)),
            (json!(above_u64.to_string()), Some(above_u64)),
            (json!(u128::MAX.to_string()), Some(u128::MAX)),
            (json!(12), None),
            (json!("340282366920938463463374607431768211456"), None),
        ];
        for method in ["nft_total_supply", "nft_supply_for_owner"] {
            for (answer, expected) in &cases {
                let mock = Mock::default().answer(method, answer.clone());
                let nft = NonFungibleToken::client(mock, account!("nft.near"));
                let result = if method == "nft_total_supply" {
                    nft.total_supply().await
                } else {
                    nft.supply_for_owner(account!("alice.near")).await
                };
                match expected {
                    Some(supply) => assert_eq!(result.unwrap(), *supply, "{method} {answer}"),
                    None => assert!(
                        matches!(result, Err(ContractError::Codec(_))),
                        "{method} {answer}: {result:?}"
                    ),
                }
            }
        }
    }

    /// Views read the final block unless `.at(..)` picks another.
    #[tokio::test]
    async fn views_read_final_unless_told_otherwise() {
        let mock = Mock::default().answer("nft_token", serde_json::Value::Null);
        let nft = NonFungibleToken::client(mock.clone(), account!("nft.near"));

        nft.token("token-1").await.unwrap();
        nft.token("token-1").at(Finality::Optimistic).await.unwrap();

        assert_eq!(
            *mock.blocks.lock().unwrap(),
            [
                BlockReference::Finality(Finality::Final),
                BlockReference::Finality(Finality::Optimistic),
            ]
        );
    }

    #[tokio::test]
    async fn tokens_decode_owner_ids_as_account_ids() {
        let token = json!({
            "token_id": "token-1",
            "owner_id": "alice.near",
            "metadata": null,
            "approved_account_ids": { "market.near": 3 },
        });
        let mock = Mock::default().answer("nft_token", token.clone());
        let nft = NonFungibleToken::client(mock, account!("nft.near"));
        let token = nft.token("token-1").await.unwrap().unwrap();
        assert_eq!(token.owner_id, account!("alice.near"));
        assert_eq!(
            token.approved_account_ids.unwrap()[&account!("market.near")],
            3
        );

        let bad = json!({ "token_id": "token-1", "owner_id": "Not An Account" });
        let mock = Mock::default().answer("nft_token", bad);
        let nft = NonFungibleToken::client(mock, account!("nft.near"));
        assert!(matches!(
            nft.token("token-1").await,
            Err(ContractError::Codec(_))
        ));
    }

    #[tokio::test]
    async fn calls_preserve_nep_171_arguments() {
        let nft = NonFungibleToken::client(Mock::default(), account!("nft.near"));
        let tgas = Gas::from_tgas(1).as_gas();

        assert_eq!(
            sent_call(
                nft.transfer(account!("alice.near"), "token-1", None)
                    .await
                    .unwrap()
            ),
            (
                "nft_transfer".to_owned(),
                json!({"receiver_id": "alice.near", "token_id": "token-1"}),
                1,
                30 * tgas
            )
        );
        assert_eq!(
            sent_call(
                nft.transfer(account!("alice.near"), "token-1", Some("memo".into()))
                    .await
                    .unwrap()
            )
            .1,
            json!({"receiver_id": "alice.near", "token_id": "token-1", "memo": "memo"})
        );
        assert_eq!(
            sent_call(
                nft.transfer_with_approval(account!("alice.near"), "token-1", 7, None)
                    .await
                    .unwrap()
            )
            .1,
            json!({"receiver_id": "alice.near", "token_id": "token-1", "approval_id": 7})
        );
        assert_eq!(
            sent_call(
                nft.transfer_with_approval(
                    account!("alice.near"),
                    "token-1",
                    7,
                    Some("sale 7".into())
                )
                .await
                .unwrap()
            )
            .1,
            json!({
                "receiver_id": "alice.near",
                "token_id": "token-1",
                "approval_id": 7,
                "memo": "sale 7",
            })
        );
        assert_eq!(
            sent_call(
                nft.transfer_call(account!("market.near"), "token-1", None, "list")
                    .await
                    .unwrap()
            ),
            (
                "nft_transfer_call".to_owned(),
                json!({"receiver_id": "market.near", "token_id": "token-1", "msg": "list"}),
                1,
                100 * tgas
            )
        );
        assert_eq!(
            sent_call(
                nft.transfer_call(
                    account!("market.near"),
                    "token-1",
                    Some("listing 7".into()),
                    "list"
                )
                .await
                .unwrap()
            )
            .1,
            json!({"receiver_id": "market.near", "token_id": "token-1", "msg": "list", "memo": "listing 7"})
        );
    }
}
