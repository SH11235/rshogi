//! 公開 API を通した試験。

mod book;
mod common;
mod cut;
mod key;
mod layer;
mod merge;
mod parents;
#[cfg(not(target_arch = "wasm32"))]
mod real;
mod similar;
mod write;
