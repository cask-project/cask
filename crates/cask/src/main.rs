#![forbid(unsafe_code)]

fn main() {
    println!("cask {}", env!("CARGO_PKG_VERSION"));
}
