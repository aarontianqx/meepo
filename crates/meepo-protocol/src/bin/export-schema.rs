//! Prints the contract bundle as JSON on stdout for `scripts/gen-types.mjs`.

use meepo_protocol::contract::contract;

fn main() {
    println!("{}", contract());
}
