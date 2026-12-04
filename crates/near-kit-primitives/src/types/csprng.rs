//! The OS CSPRNG, adapted to `rand_core` 0.10's infallible traits.
//!
//! [`SysRng`] only implements the fallible `TryRng`/`TryCryptoRng`, and every
//! caller is an infallible `pub fn` with nowhere to report an entropy failure.
//! So a failing OS source panics (as `rand` 0.8's `OsRng` did) rather than
//! falling back to a weaker one.
//!
//! [`SysRng`]: getrandom::SysRng

use getrandom::SysRng;
use getrandom::rand_core::{Rng as _, UnwrapErr};

pub(crate) fn os_csprng() -> UnwrapErr<SysRng> {
    UnwrapErr(SysRng)
}

pub(crate) fn fill_random(dst: &mut [u8]) {
    os_csprng().fill_bytes(dst);
}
