# Builds the test agent (integration/src/bin/agent.rs) as a static binary for
# AgentCore Runtime.
# The compiler runs on the build host architecture and cross-compiles to the
# target platform, so an x86 host produces the required linux/arm64 image
# without emulation.
#
#   docker buildx build -f integration/Dockerfile --platform linux/arm64 \
#     --build-arg AGENT_REVISION=$(git rev-parse HEAD) -t test-agent .

FROM --platform=$BUILDPLATFORM public.ecr.aws/docker/library/rust:1-slim AS build
ARG TARGETARCH
ARG AGENT_REVISION=unknown
WORKDIR /src
COPY . .
RUN case "$TARGETARCH" in \
      arm64) target=aarch64-unknown-linux-musl ;; \
      amd64) target=x86_64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$target" \
    && AGENT_REVISION="$AGENT_REVISION" RUSTFLAGS="-C linker=rust-lld" \
       cargo build --locked --release --manifest-path integration/Cargo.toml --bin agent --target "$target" \
    && cp "integration/target/$target/release/agent" /agent

FROM scratch
COPY --from=build /agent /agent
# AgentCore Runtime microVMs have no /.dockerenv file. This variable makes the
# server listen on all interfaces.
ENV DOCKER_CONTAINER=1
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/agent"]
