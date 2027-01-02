//! XHarness CLI 二进制：薄封装，实际逻辑在 `xharness_cli::run`。

#[tokio::main]
async fn main() -> xharness_cli::Result {
    xharness_cli::run(std::env::args().skip(1)).await
}
