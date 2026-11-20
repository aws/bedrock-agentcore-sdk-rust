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

The app serves `POST /invocations` and `GET /ping` on port 8080. [examples/echo.rs](examples/echo.rs) is a complete agent.

## Get credentials from AgentCore Identity

```rust
use bedrock_agentcore::identity::IdentityClient;

async fn call_orders(identity: &IdentityClient) -> Result<(), bedrock_agentcore::Error> {
    let key = identity.api_key("orders-api").send().await?;
    // Pass `key.expose()` to the orders client where the request is made.
    Ok(())
}
```

Create one `IdentityClient` at startup from the AWS configuration of the application. Inside an invocation, each request uses the workload access token that AgentCore Runtime sent with it. Elsewhere, give the request a token with `.workload_access_token(..)`. [examples/api_key.rs](examples/api_key.rs) is a complete agent.

## Features

| Feature | Default | Provides |
| --- | --- | --- |
| `runtime` | yes | The HTTP server for AgentCore Runtime. |
| `identity` | yes | The client of AgentCore Identity. It depends on the AWS SDK for Rust. |

Each feature can be used alone, for example `default-features = false, features = ["runtime"]` for an agent that does not use AgentCore Identity. With neither, the crate has no networking dependencies.

## Development

```sh
just build
just test
just check
```

[integration/README.md](integration/README.md) describes the socket, container and live tests.

## Security

See [CONTRIBUTING](CONTRIBUTING.md#security-issue-notifications) for more information.

## License

This project is licensed under the Apache-2.0 License.
