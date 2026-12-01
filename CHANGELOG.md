# Changelog

## v0.1.0

## What's Changed
* ci: add build and test workflow using just by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/1
* feat(runtime): serve /invocations and /ping, with an echo example by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/3
* feat(runtime): request context, forwarded-header rules and ambient context by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/15
* feat(runtime): Accept negotiation, explicit status, raw responses and panic handling by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/16
* feat(runtime): SSE streaming with error events and heartbeats by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/17
* feat(runtime): background task tracking and HealthyBusy ping status by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/18
* feat(runtime): customer routes and an exported axum router by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/19
* feat(runtime): shutdown with a grace deadline by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/21
* test(runtime): integration tests over sockets, a container and AgentCore Runtime, with CI and AWS bootstrap by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/4
* ci: report unit and integration coverage with Codecov by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/20
* feat(identity): client, workload token resolution and API keys by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/22
* feat(identity): OAuth2 tokens with user consent and polling by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/23
* feat(identity): forward the workload access token on invocations by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/24
* ci: parallelize validation and install coverage binaries by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/27
* test(identity): cover Identity over HTTP and in the runtime container by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/25
* test(identity): verify API key and OAuth2 retrieval on AgentCore by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/26
* feat(runtime): apply tower layers to the whole app by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/28
* ci: run every CI job locally with just ci-local and just live-local by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/31
* feat(runtime): serve the build warmup hook by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/29
* Runtime/warmup impl by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/32
* ci: scan the commit history for secrets with Rusty Hog by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/33
* fix(runtime): correct the bugbash findings and add workload identity credentials by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/34
* fix(deps): remove the legacy rustls 0.21 stack from both lock files by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/37
* fix: correct the remaining bugbash findings in the runtime server and Identity by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/36
* test(live): send the shutdown deadline invocation without the coverage call by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/40
* ci: add a crates.io release workflow by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/39
* docs(examples): write the example agents with the Strands Agents SDK by @tejaskash in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/38
* docs(readme): add a quick start for the 0.1.0 release by @sanjanaagarw in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/42

## New Contributors
* @sanjanaagarw made their first contribution in https://github.com/aws/bedrock-agentcore-sdk-rust/pull/22

**Full Changelog**: https://github.com/aws/bedrock-agentcore-sdk-rust/commits/v0.1.0

[Changes merged after preparation](https://github.com/aws/bedrock-agentcore-sdk-rust/compare/034060bf2f51f7341266abfbcdc54306cb411e16...v0.1.0)
