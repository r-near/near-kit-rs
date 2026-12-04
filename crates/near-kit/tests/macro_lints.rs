#![cfg(feature = "contracts")]
#![deny(clippy::all, clippy::pedantic)]

use serde::Serialize;

#[derive(Serialize)]
pub struct Args {
    pub value: u64,
}

#[near_kit::contract]
pub trait ManyMethods {
    fn v1(&self, #[args] args: Args) -> u64;
    fn v2(&self, #[args] args: Args) -> u64;
    fn v3(&self, value: u64) -> u64;
    fn v4(&self, value: u64) -> u64;
    #[call]
    fn c1(&mut self, #[args] args: Args);
    #[call]
    fn c2(&mut self, #[args] args: Args);
    #[call]
    fn c3(&mut self, value: u64);
    #[call]
    fn c4(&mut self, value: u64);
    fn v5(&self, account_id: &str, limit: Option<u32>, args: Args) -> u64;
    #[call]
    fn c5(&mut self, a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8);
    #[call]
    fn c6(&mut self, account_id: &str);
}

#[near_kit::contract(borsh)]
pub trait BorshMethods {
    fn v(&self, a: u64, b: Vec<u8>) -> u64;
    #[call]
    fn c(&mut self, a: u64, b: Vec<u8>);
}

#[test]
fn many_methods_expand() {
    let call = ManyMethods::c1(Args { value: 1 });
    assert!(call.into_action().is_ok());
}
