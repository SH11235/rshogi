//! 大きな定跡ファイル (`.db`・`.ybb`) を、全体を読み込まずに引き、切り出し、合流して書き出す。
//!
//! ファイルの読み取りは [`source::ReadAt`] だけを通るので、ブラウザの Worker のようにファイルシステムの無い
//! 環境でも動く。

pub mod book;
pub mod cut;
pub mod error;
pub mod key;
pub mod layer;
pub mod merge;
pub mod parents;
pub mod similar;
pub mod solve;
pub mod source;
pub mod write;
