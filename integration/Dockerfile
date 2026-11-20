# Builds the test agent (integration/src/bin/agent.rs) as a static binary for
# AgentCore Runtime.
# The compiler runs on the build host architecture and cross-compiles to the
# target platform, so an x86 host produces the required linux/arm64 image
# without emulation.
#
#   docker buildx build -f integration/Dockerfile --platform linux/arm64 \
#     --build-arg AGENT_REVISION=$(git rev-parse HEAD) -t test-agent .

ARG RUST_VERSION=1
FROM --platform=$BUILDPLATFORM public.ecr.aws/docker/library/rust:${RUST_VERSION}-slim AS build
ARG TARGETARCH
ARG AGENT_REVISION=unknown
ARG COVERAGE=0
WORKDIR /src
COPY . .
RUN case "$TARGETARCH" in \
      arm64) target=aarch64-unknown-linux-musl ;; \
      amd64) target=x86_64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && rustup target add "$target" \
    && flags="-C linker=rust-lld" \
    && if [ "$COVERAGE" = 1 ]; then flags="$flags -C instrument-coverage -C debuginfo=2 --cfg coverage"; fi \
    && AGENT_REVISION="$AGENT_REVISION" RUSTFLAGS="$flags" \
       cargo build --locked --release --manifest-path integration/Cargo.toml --bin agent --target "$target" \
    && cp "integration/target/$target/release/agent" /agent \
    && rustc -vV > /rustc-version \
    && mkdir /profiles

FROM scratch
COPY --from=build /agent /agent
COPY --from=build /rustc-version /rustc-version
COPY --from=build --chown=65532:65532 /profiles /profiles
# AgentCore Runtime microVMs have no /.dockerenv file. This variable makes the
# server listen on all interfaces.
ENV DOCKER_CONTAINER=1
ENV LLVM_PROFILE_FILE=/profiles/agent.profraw
EXPOSE 8080
USER 65532:65532
ENTRYPOINT ["/agent"]
