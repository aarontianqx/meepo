//! Prints the contract bundle as JSON on stdout for worker protocol consumers.

use meepo_protocol::contract::contract;

fn main() {
    println!("{}", contract());
}
