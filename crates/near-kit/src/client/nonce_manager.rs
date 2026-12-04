use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::error::{Error, RpcError};
use crate::trace;
use crate::types::{AccountId, CryptoHash, PublicKey};

use super::rpc::{METHOD_NOT_FOUND, RpcClient};

#[derive(Clone, Debug)]
pub(super) struct Chain {
    id: String,
    genesis: Option<CryptoHash>,
}

impl Chain {
    fn key(&self, account_id: &AccountId, public_key: &PublicKey) -> Key {
        let chain = match self.genesis {
            Some(hash) => ChainKey::Genesis(hash),
            None => ChainKey::Id(self.id.clone()),
        };
        (chain, account_id.clone(), public_key.clone())
    }
}

#[derive(Clone, Copy, Debug)]
enum Genesis {
    Hash(CryptoHash),
    /// The backend doesn't serve `status`: nonces are cached by chain id.
    Unsupported,
}

#[derive(Debug, Default)]
pub(super) struct GenesisHash(Mutex<Option<Genesis>>);

impl GenesisHash {
    fn lock(&self) -> MutexGuard<'_, Option<Genesis>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The chain `rpc` serves, asking the node for its genesis hash until it
    /// answers.
    ///
    /// A backend that can't report its genesis hash (it answers `status` with
    /// JSON-RPC "method not found") shares nonces by chain id, for good. Any
    /// other failure is returned, and nothing is cached: a draw by chain id
    /// next to another client's draw by genesis hash, for one chain, could
    /// hand out a nonce twice.
    pub(super) async fn chain(&self, rpc: &RpcClient, chain_id: &str) -> Result<Chain, Error> {
        let known = *self.lock();
        let genesis = match known {
            Some(genesis) => genesis,
            None => {
                let genesis = match rpc.status().await {
                    Ok(status) => Genesis::Hash(status.genesis_hash),
                    Err(RpcError::Rpc {
                        code: METHOD_NOT_FOUND,
                        ..
                    }) => {
                        trace::debug!("No status method; caching nonces by chain id");
                        Genesis::Unsupported
                    }
                    Err(error) => return Err(error.into()),
                };
                *self.lock() = Some(genesis);
                genesis
            }
        };
        Ok(Chain {
            id: chain_id.to_owned(),
            genesis: match genesis {
                Genesis::Hash(hash) => Some(hash),
                Genesis::Unsupported => None,
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ChainKey {
    /// The chain's genesis hash: one per chain, however its RPC URL or chain
    /// id is spelled, and distinct for two chains that share a chain id (two
    /// local sandboxes, say).
    Genesis(CryptoHash),
    /// The configured chain id, for a backend that can't report its genesis.
    Id(String),
}

type Key = (ChainKey, AccountId, PublicKey);

/// Manages nonces for concurrent transactions.
///
/// Prevents nonce collisions when sending multiple transactions in parallel
/// by caching nonces in memory and incrementing them under a lock.
pub struct NonceManager {
    /// Per key, the last nonce handed out.
    nonces: Mutex<HashMap<Key, u64>>,
}

impl Default for NonceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl NonceManager {
    /// Create a new nonce manager.
    pub fn new() -> Self {
        Self {
            nonces: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Key, u64>> {
        // The map only holds integers, each written in one step, so a panic
        // elsewhere while the lock was held can't leave it half-updated.
        self.nonces.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Get the next nonce for an access key on a chain.
    ///
    /// Takes the key's nonce from a view (or a rejection) and returns
    /// `max(cached, chain_nonce) + 1`. This handles both the initial fetch
    /// and concurrent increments: when multiple transactions race, the cached
    /// value stays ahead of the (stale) chain nonce, and a view older than
    /// an earlier one (a final view after an optimistic one) never takes the
    /// sequence back.
    ///
    /// Fails, leaving the entry as it was, when no nonce follows: the node
    /// reported a nonce of `u64::MAX`.
    pub(super) fn next(
        &self,
        chain: &Chain,
        account_id: &AccountId,
        public_key: &PublicKey,
        chain_nonce: u64,
    ) -> Result<u64, Error> {
        let key = chain.key(account_id, public_key);
        let mut nonces = self.lock();
        let cached = nonces.get(&key).copied();
        let current = cached.map_or(chain_nonce, |cached| cached.max(chain_nonce));
        let next = current
            .checked_add(1)
            .ok_or_else(|| no_next_nonce(current))?;
        nonces.insert(key, next);
        Ok(next)
    }

    /// Drop the cached nonce for an access key once the node rejected
    /// `tx_nonce` as too large, so the next call starts from the chain's view
    /// again. Only this chain's entry goes.
    ///
    /// Nothing is dropped when the entry is already below `tx_nonce`: another
    /// send's rejection reset it and nonces were handed out from the view
    /// since (all of them below the rejected one), so dropping it would let
    /// the next send draw one of those again.
    pub(super) fn forget_rejected(
        &self,
        chain: &Chain,
        account_id: &AccountId,
        public_key: &PublicKey,
        tx_nonce: u64,
    ) {
        let key = chain.key(account_id, public_key);
        let mut nonces = self.lock();
        if nonces.get(&key).is_some_and(|&cached| cached >= tx_nonce) {
            nonces.remove(&key);
        }
    }
}

pub(super) fn no_next_nonce(nonce: u64) -> Error {
    RpcError::InvalidResponse(format!("access key nonce {nonce} has no next nonce")).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alice() -> AccountId {
        "alice.testnet".parse().unwrap()
    }

    fn alice_key() -> PublicKey {
        "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"
            .parse()
            .unwrap()
    }

    fn genesis(id: &str, byte: u8) -> Chain {
        Chain {
            id: id.to_owned(),
            genesis: Some(CryptoHash::from_bytes([byte; 32])),
        }
    }

    fn by_id(id: &str) -> Chain {
        Chain {
            id: id.to_owned(),
            genesis: None,
        }
    }

    fn testnet() -> Chain {
        genesis("testnet", 1)
    }

    fn draw(manager: &NonceManager, chain: &Chain, chain_nonce: u64) -> u64 {
        manager
            .next(chain, &alice(), &alice_key(), chain_nonce)
            .unwrap()
    }

    fn next(manager: &NonceManager, chain_nonce: u64) -> u64 {
        draw(manager, &testnet(), chain_nonce)
    }

    fn forget_rejected(manager: &NonceManager, tx_nonce: u64) {
        manager.forget_rejected(&testnet(), &alice(), &alice_key(), tx_nonce);
    }

    #[test]
    fn test_nonce_manager_caching() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 10), 11);
        assert_eq!(next(&manager, 10), 12);
        assert_eq!(next(&manager, 10), 13);
    }

    #[test]
    fn test_chain_catches_up() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 10), 11);
        assert_eq!(next(&manager, 15), 16);
    }

    #[test]
    fn test_different_keys() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 10), 11);

        let bob: AccountId = "bob.testnet".parse().unwrap();
        let bob_key: PublicKey = "ed25519:22skMptHjFWNyuEWY22ftn2AbLPSYpmYwGJRGwpNHbTV"
            .parse()
            .unwrap();
        let nonce_bob = manager.next(&testnet(), &bob, &bob_key, 20).unwrap();
        assert_eq!(nonce_bob, 21);

        assert_eq!(next(&manager, 10), 12);
    }

    #[test]
    fn test_different_chains() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 10), 11);

        assert_eq!(draw(&manager, &genesis("mainnet", 2), 50), 51);

        assert_eq!(next(&manager, 10), 12);
    }

    #[test]
    fn test_ak_nonce_from_error() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 10), 11);
        assert_eq!(next(&manager, 100), 101);
        assert_eq!(next(&manager, 100), 102);
    }

    #[test]
    fn test_rejection_resets_the_entry() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 500), 501);
        assert_eq!(next(&manager, 500), 502);
        forget_rejected(&manager, 502);
        assert_eq!(next(&manager, 10), 11);
    }

    #[test]
    fn test_stale_rejection_keeps_newer_reservations() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 500), 501);
        assert_eq!(next(&manager, 500), 502);
        forget_rejected(&manager, 501);
        assert_eq!(next(&manager, 10), 11);
        // The second rejection arrives late. Dropping the entry now would
        // hand 11 out again; it stays, so the second retry takes 12.
        forget_rejected(&manager, 502);
        assert_eq!(next(&manager, 10), 12);
    }

    #[test]
    fn test_lower_ak_nonce_uses_cache() {
        let manager = NonceManager::new();
        assert_eq!(next(&manager, 100), 101);
        assert_eq!(next(&manager, 100), 102);
        assert_eq!(next(&manager, 100), 103);
        assert_eq!(next(&manager, 90), 104);
    }

    #[test]
    fn two_chains_with_one_id_keep_separate_sequences() {
        // Two sandboxes: both "sandbox", same root key, distinct genesis. The
        // shorter chain draws first. When sequences were told apart by the
        // height bound alone, the taller chain's draw lifted the short one's
        // and the short chain's next draw started over at 121_000_001.
        let manager = NonceManager::new();
        let short = genesis("sandbox", 3);
        let tall = genesis("sandbox", 4);
        assert_eq!(draw(&manager, &short, 121_000_000), 121_000_001);
        assert_eq!(draw(&manager, &tall, 1_086_000_000), 1_086_000_001);
        assert_eq!(draw(&manager, &short, 121_000_000), 121_000_002);
        assert_eq!(draw(&manager, &tall, 1_086_000_000), 1_086_000_002);
    }

    #[test]
    fn rejection_drops_only_its_own_chain() {
        let manager = NonceManager::new();
        let short = genesis("sandbox", 3);
        let tall = genesis("sandbox", 4);
        assert_eq!(draw(&manager, &short, 121_000_000), 121_000_001);
        assert_eq!(draw(&manager, &tall, 1_086_000_000), 1_086_000_001);
        manager.forget_rejected(&tall, &alice(), &alice_key(), 1_086_000_001);
        assert_eq!(draw(&manager, &short, 121_000_000), 121_000_002);
        assert_eq!(draw(&manager, &tall, 5), 6);
        manager.forget_rejected(&short, &alice(), &alice_key(), 121_000_002);
        assert_eq!(draw(&manager, &tall, 5), 7);
        assert_eq!(draw(&manager, &short, 7), 8);
    }

    #[test]
    fn one_genesis_is_one_sequence_whatever_the_chain_id() {
        let manager = NonceManager::new();
        assert_eq!(draw(&manager, &genesis("mainnet", 5), 10), 11);
        assert_eq!(draw(&manager, &genesis("near-mainnet", 5), 10), 12);
    }

    #[test]
    fn an_older_view_keeps_a_newer_reservation() {
        let manager = NonceManager::new();
        let chain = genesis("older-view", 6);
        // A delegate drew from an optimistic view after the key was re-added
        // at height 102.
        assert_eq!(draw(&manager, &chain, 102_000_000), 102_000_001);
        assert_eq!(draw(&manager, &chain, 50), 102_000_002);
        assert_eq!(draw(&manager, &chain, 102_000_000), 102_000_003);
    }

    #[test]
    fn chains_known_only_by_id_share_by_id() {
        let manager = NonceManager::new();
        assert_eq!(draw(&manager, &by_id("no-status"), 10), 11);
        assert_eq!(draw(&manager, &by_id("no-status"), 10), 12);
        assert_eq!(draw(&manager, &by_id("other"), 10), 11);
    }

    #[test]
    fn u64_max_is_an_error_and_leaves_no_entry() {
        let manager = NonceManager::new();
        let error = manager
            .next(&testnet(), &alice(), &alice_key(), u64::MAX)
            .unwrap_err();
        assert!(
            matches!(&error, Error::Rpc(e) if matches!(**e, RpcError::InvalidResponse(_))),
            "{error:?}"
        );
        assert_eq!(next(&manager, 10), 11);
    }
}
