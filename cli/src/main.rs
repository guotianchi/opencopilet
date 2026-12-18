//! OpenCopilet CLI 二进制：薄封装，实际逻辑在 `mcpilot_cli::run`。

#[tokio::main]
async fn main() -> mcpilot_cli::Result {
    mcpilot_cli::run(std::env::args().skip(1)).await
}
