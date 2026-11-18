# Amazon Bedrock AgentCore SDK for Rust

The Rust SDK for [Amazon Bedrock AgentCore](https://aws.amazon.com/bedrock/agentcore/).

This crate is under development.

## Host an agent on AgentCore Runtime

```rust
use bedrock_agentcore::{RequestContext, runtime::BedrockAgentCoreApp};
use serde_json::{Value, json};

async fn handle(payload: Value, ctx: RequestContext) -> Result<Value, std::convert::Infallible> {
    Ok(json!({ "echo": payload, "session_id": ctx.session_id() }))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await
}
```

The app serves `POST /invocations` and `GET /ping` on port 8080. [examples/echo.rs](examples/echo.rs) is a complete agent, and [integration/Dockerfile](integration/Dockerfile) builds it as the `linux/arm64` image that AgentCore Runtime requires.

## Development

```sh
just build
just test
just check
```

[integration/README.md](integration/README.md) describes the container and live tests.

## Security

See [CONTRIBUTING](CONTRIBUTING.md#security-issue-notifications) for more information.

## License

This project is licensed under the Apache-2.0 License.
