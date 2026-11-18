# Builds one example of this crate as a static binary for AgentCore Runtime.
# The compiler runs on the build host architecture and cross-compiles to the
# target platform, so an x86 host produces the required linux/arm64 image
# without emulation.
#
#   docker buildx build -f integration/Dockerfile --platform linux/arm64 \
#     --build-arg AGENT_REVISION=$(git rev-parse HEAD) -t echo-agent .

FROM --platform=$BUILDPLATFORM public.ecr.aws/docker/library/rust:1-slim AS build
ARG TARGETARCH
ARG EXAMPLE=echo
ARG AGENT_REVISION=unknown
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY examples examples
RUN case "$TARGETARCH" in \
      arm64) target=aarch64-unknown-linux-musl ;; \
      amd64) target=x86_64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$target" \
    && AGENT_REVISION="$AGENT_REVISION" RUSTFLAGS="-C linker=rust-lld" \
       cargo build --locked --release --example "$EXAMPLE" --target "$target" \
    && cp "target/$target/release/examples/$EXAMPLE" /agent

FROM scratch
COPY --from=build /agent /agent
# AgentCore Runtime microVMs have no /.dockerenv file. This variable makes the
# server listen on all interfaces.
ENV DOCKER_CONTAINER=1
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/agent"]
