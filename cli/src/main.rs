//! OpenCopilet CLI 二进制：薄封装，实际逻辑在 `opencopilet_cli::run`。

#[tokio::main]
async fn main() -> opencopilet_cli::Result {
    opencopilet_cli::run(std::env::args().skip(1)).await
}
