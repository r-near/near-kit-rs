//! The state init a view function call runs with (nearcore 2.15).

use serde::Serialize;

use super::{RawStateInit, StateInit, StateInitV1, UniversalStateInit, UniversalStateInitV1};

/// The state init a view function call runs with: the `state_init` of a
/// `call_function` query (nearcore 2.15+).
///
/// If the account has no state yet, the node installs this state init for the
/// call only, as its action would, and runs the view on the result. Nothing is
/// written. The account need not exist, so a view can run on a `0s` or `0u`
/// account before anyone funds it. If the account is already initialized, the
/// node only checks that the state init derives to it and runs the view on
/// the account's own state.
///
/// A state init that doesn't derive to the account fails the view with
/// `INVALID_STATE_INIT`; a deterministic one whose global contract isn't
/// published fails with `NO_GLOBAL_CONTRACT_CODE`. A node before 2.15
/// ignores the state init.
///
/// It serializes to the JSON nearcore takes. It converts from the values the state init actions take:
///
/// ```rust
/// use near_kit_primitives::protocol::{GlobalContractId, StateInitV1, UniversalStateInitV1};
/// use near_kit_primitives::rpc::ViewStateInit;
///
/// let code = GlobalContractId::AccountId("ft.near".parse()?);
///
/// // A deterministic (`0s`) account's NEP-616 state init.
/// let state_init = ViewStateInit::from(StateInitV1::code(code.clone()).with_data_entry("k", "v"));
/// assert_eq!(
///     serde_json::to_value(&state_init)?,
///     serde_json::json!({
///         "deterministic": { "code": { "account_id": "ft.near" }, "data": { "aw==": "dg==" } }
///     }),
/// );
///
/// // A universal (`0u`) account's state init, sent as its raw bytes.
/// let state_init = ViewStateInit::from(UniversalStateInitV1::default().with_code(code));
/// assert!(matches!(state_init, ViewStateInit::Universal(_)));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(into = "Wire")]
pub enum ViewStateInit {
    /// A deterministic (`0s`) account's NEP-616 state init, as the
    /// `DeterministicStateInit` action carries it.
    Deterministic(StateInit),
    /// A universal (`0u`) account's state init, as the raw bytes the
    /// `UniversalStateInit` action carries. They are sent as they are.
    Universal(RawStateInit),
}

impl From<StateInit> for ViewStateInit {
    fn from(state_init: StateInit) -> Self {
        Self::Deterministic(state_init)
    }
}

impl From<StateInitV1> for ViewStateInit {
    fn from(state_init: StateInitV1) -> Self {
        Self::Deterministic(state_init.into())
    }
}

impl From<RawStateInit> for ViewStateInit {
    fn from(state_init: RawStateInit) -> Self {
        Self::Universal(state_init)
    }
}

impl From<&UniversalStateInit> for ViewStateInit {
    fn from(state_init: &UniversalStateInit) -> Self {
        Self::Universal(state_init.into())
    }
}

impl From<UniversalStateInit> for ViewStateInit {
    fn from(state_init: UniversalStateInit) -> Self {
        Self::Universal(state_init.into())
    }
}

impl From<UniversalStateInitV1> for ViewStateInit {
    fn from(state_init: UniversalStateInitV1) -> Self {
        Self::Universal(state_init.into())
    }
}

/// nearcore's `StateInitView`: a deterministic state init is its V1 fields
/// without the version tag, a universal one its raw bytes in base64.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Wire {
    Deterministic(StateInitV1),
    Universal(RawStateInit),
}

impl From<ViewStateInit> for Wire {
    fn from(state_init: ViewStateInit) -> Self {
        match state_init {
            ViewStateInit::Deterministic(StateInit::V1(state_init)) => {
                Self::Deterministic(state_init)
            }
            ViewStateInit::Universal(state_init) => Self::Universal(state_init),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::types::{CryptoHash, GlobalContractId};

    #[test]
    fn deterministic_writes_nearcores_state_init_view() {
        let hash = CryptoHash::hash(b"code");
        let cases = [
            (
                StateInitV1::code(hash).with_data_entry(b"k".to_vec(), b"v".to_vec()),
                json!({"deterministic": {
                    "code": {"hash": hash.to_string()},
                    "data": {"aw==": "dg=="},
                }}),
            ),
            (
                StateInitV1::code(GlobalContractId::AccountId("p.near".parse().unwrap())),
                json!({"deterministic": {"code": {"account_id": "p.near"}, "data": {}}}),
            ),
        ];
        for (state_init, wire) in cases {
            let view = ViewStateInit::from(state_init.clone());
            assert_eq!(view, ViewStateInit::Deterministic(state_init.into()));
            assert_eq!(serde_json::to_value(&view).unwrap(), wire);
        }
    }

    #[test]
    fn universal_writes_its_raw_bytes() {
        let view = ViewStateInit::from(RawStateInit(vec![4, 5, 6]));
        let wire = json!({"universal": "BAUG"});
        assert_eq!(serde_json::to_value(&view).unwrap(), wire);

        let typed: UniversalStateInit = UniversalStateInitV1::default()
            .with_code(CryptoHash::hash(b"code"))
            .into();
        let raw = RawStateInit::from(&typed);
        assert_eq!(ViewStateInit::from(&typed), ViewStateInit::Universal(raw));
    }
}
